//! What comes back when something is asked of a terminal session.
//!
//! - Everything a reader might still be given sits at or behind where the
//!   session's output has actually reached, so those four fields are one
//!   [`OutputPosition`] built together.
//! - A session's event log is a run of events, a point everything before which
//!   is gone, and the id the next event will take. Those three only make sense
//!   together, so they are one [`EventLog`].

use std::num::NonZeroU8;

use serde::{Deserialize, Serialize};
use trogonai_harness_types::SessionId;

use crate::attention::AttentionState;
use crate::authority::AllowedControls;
use crate::checkpoint::ScreenRecovery;
use crate::cursor::{RawCursor, RawGap, RawRange};
use crate::input::{ClosePolicy, Signal};
use crate::lifecycle::{Action, Lifecycle};
use crate::limits::{MAX_HOST_FRAME_BYTES, MAX_LIST_RESULTS, MAX_WRITE_BYTES};
use crate::render::{Dimensions, RenderSnapshot};
use crate::shell::{Backend, PersistenceLevel};
use crate::text::{AuthorityText, CommandText, ShellPath};

/// Something offered to a reader that the session has not written yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InvalidOutputPositionError {
    /// Unread output was offered past where the session has written to.
    #[error("output cannot be unread past the point it was written")]
    UnreadRangeAhead,
    /// A gap was reported past where the session has written to.
    #[error("output cannot be missing past the point it was written")]
    GapAhead,
    /// A saved screen was offered from past where the session has written to.
    #[error("a saved screen cannot be taken from past the point the output was written")]
    CheckpointAhead,
}

/// The name [`InvalidOutputPositionError`] had before every error type ended in `Error`.
pub type InvalidOutputPosition = InvalidOutputPositionError;

/// Where a session's output has reached, and what of it can still be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OutputPosition {
    cursor: RawCursor,
    unread_range: Option<RawRange>,
    raw_gap: Option<RawGap>,
    screen_recovery: ScreenRecovery,
}

impl OutputPosition {
    /// A position, if everything it offers is output the session has written.
    ///
    /// # Errors
    ///
    /// [`InvalidOutputPositionError`] when the unread range, the gap or the saved
    /// screen runs past the cursor. Each of those is a promise about output
    /// that exists, and output past the cursor does not.
    pub fn new(
        cursor: RawCursor,
        unread_range: Option<RawRange>,
        raw_gap: Option<RawGap>,
        screen_recovery: ScreenRecovery,
    ) -> Result<Self, InvalidOutputPositionError> {
        if unread_range.is_some_and(|range| range.end() > cursor) {
            return Err(InvalidOutputPositionError::UnreadRangeAhead);
        }
        if raw_gap.is_some_and(|gap| gap.available_from() > cursor) {
            return Err(InvalidOutputPositionError::GapAhead);
        }
        if let ScreenRecovery::Available(checkpoint) = screen_recovery
            && !checkpoint.anchored_at(cursor)
        {
            return Err(InvalidOutputPositionError::CheckpointAhead);
        }
        Ok(Self {
            cursor,
            unread_range,
            raw_gap,
            screen_recovery,
        })
    }

    /// How far the session has written.
    #[must_use]
    pub const fn cursor(self) -> RawCursor {
        self.cursor
    }

    /// What a reader has not been given yet.
    #[must_use]
    pub const fn unread_range(self) -> Option<RawRange> {
        self.unread_range
    }

    /// What is gone and will not be given at all.
    #[must_use]
    pub const fn raw_gap(self) -> Option<RawGap> {
        self.raw_gap
    }

    /// What there is to go on if the screen is asked for.
    #[must_use]
    pub const fn screen_recovery(self) -> ScreenRecovery {
        self.screen_recovery
    }
}

/// What a terminal session is right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "SessionFactsWire", into = "SessionFactsWire")]
pub struct SessionFacts {
    /// Which session.
    pub session_id: SessionId,
    /// What state it is in.
    pub lifecycle: Lifecycle,
    /// Who is watching it and who may type into it.
    pub attention: AttentionState,
    /// What runs it.
    pub backend: Backend,
    /// How it survives.
    pub persistence: PersistenceLevel,
    /// Whether the model may manage it directly.
    pub model_managed: bool,
    /// Whether its wait window ran out.
    pub timed_out: bool,
    /// Where its output has reached.
    pub output: OutputPosition,
    /// What the caller may ask of it next.
    pub next_actions: AllowedControls,
}

/// Output offered past where the session wrote, or more of it than fits a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InvalidReadResultError {
    /// More output than one frame carries.
    #[error("a read brings back at most {MAX_HOST_FRAME_BYTES} bytes")]
    TooMuchOutput,
    /// A range past where the session has written to.
    #[error("output cannot be read from past the point it was written")]
    RangeAhead,
}

/// The name [`InvalidReadResultError`] had before every error type ended in `Error`.
pub type InvalidReadResult = InvalidReadResultError;

/// What a session has written since a reader last looked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReadResultWire", into = "ReadResultWire")]
pub struct ReadResult {
    session: SessionFacts,
    output: Vec<u8>,
    raw_range: Option<RawRange>,
}

impl ReadResult {
    /// A read, if what it brings back is output that was written.
    ///
    /// # Errors
    ///
    /// [`InvalidReadResultError`] when the output is larger than a frame carries or
    /// the range runs past where the session has written to.
    pub fn new(
        session: SessionFacts,
        output: Vec<u8>,
        raw_range: Option<RawRange>,
    ) -> Result<Self, InvalidReadResultError> {
        if output.len() > MAX_HOST_FRAME_BYTES {
            return Err(InvalidReadResultError::TooMuchOutput);
        }
        if raw_range.is_some_and(|range| range.end() > session.output.cursor()) {
            return Err(InvalidReadResultError::RangeAhead);
        }
        Ok(Self {
            session,
            output,
            raw_range,
        })
    }

    /// What the session is.
    #[must_use]
    pub const fn session(&self) -> &SessionFacts {
        &self.session
    }

    /// What it wrote.
    #[must_use]
    pub fn output(&self) -> &[u8] {
        &self.output
    }

    /// Which stretch of the output this was.
    #[must_use]
    pub const fn raw_range(&self) -> Option<RawRange> {
        self.raw_range
    }
}

/// The screen a session is showing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenResult {
    /// What the session is.
    pub session: SessionFacts,
    /// What it is showing.
    pub snapshot: RenderSnapshot,
}

/// More bytes accepted than a write carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a write carries at most {MAX_WRITE_BYTES} bytes, so no more can be accepted")]
pub struct TooManyAcceptedBytesError;

/// The name [`TooManyAcceptedBytesError`] had before every error type ended in `Error`.
pub type TooManyAcceptedBytes = TooManyAcceptedBytesError;

/// What came of typing into a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WriteResultWire", into = "WriteResultWire")]
pub struct WriteResult {
    session: SessionFacts,
    accepted_bytes: u32,
}

impl WriteResult {
    /// A write, if it accepted no more than a write carries.
    ///
    /// # Errors
    ///
    /// [`TooManyAcceptedBytesError`] when more was accepted than could have been
    /// sent.
    pub fn new(session: SessionFacts, accepted_bytes: u32) -> Result<Self, TooManyAcceptedBytesError> {
        if accepted_bytes as usize > MAX_WRITE_BYTES {
            return Err(TooManyAcceptedBytesError);
        }
        Ok(Self {
            session,
            accepted_bytes,
        })
    }

    /// What the session is.
    #[must_use]
    pub const fn session(&self) -> &SessionFacts {
        &self.session
    }

    /// How much of what was sent was taken.
    #[must_use]
    pub const fn accepted_bytes(&self) -> u32 {
        self.accepted_bytes
    }
}

/// Why waiting on a session stopped waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "ReturnOutcomeWire", into = "ReturnOutcomeWire")]
pub enum ReturnOutcome {
    /// The session started, which is all that was waited for.
    Started,
    /// What was waited for happened.
    ConditionMet,
    /// It did not happen in time.
    SafetyCeiling,
    /// The wait was called off.
    Cancelled,
    /// The child ended with this status.
    Exited(u8),
    /// The child was killed by this signal.
    Signal(NonZeroU8),
}

/// What came of opening a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartResult {
    /// What the session is.
    pub session: SessionFacts,
    /// Why starting stopped waiting.
    pub outcome: ReturnOutcome,
}

/// What came of waiting on a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitResult {
    /// What the session is.
    pub session: SessionFacts,
    /// Why the wait stopped waiting.
    pub outcome: ReturnOutcome,
}

/// What a session is, in as much detail as anybody asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectResult {
    /// What the session is.
    pub session: SessionFacts,
    /// Which shell it runs.
    pub shell: ShellPath,
    /// Where it runs.
    pub cwd: AuthorityText,
    /// What it was told to run, when it was told to run something.
    pub command: Option<CommandText>,
}

/// More sessions than one listing may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a listing names at most {MAX_LIST_RESULTS} sessions")]
pub struct TooManySessionsError;

/// The name [`TooManySessionsError`] had before every error type ended in `Error`.
pub type TooManySessions = TooManySessionsError;

/// The terminal sessions there are.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "ListResultWire", into = "ListResultWire")]
pub struct ListResult(Vec<SessionFacts>);

impl ListResult {
    /// A listing, if it names no more sessions than a listing names.
    ///
    /// # Errors
    ///
    /// [`TooManySessionsError`] when there are more than [`MAX_LIST_RESULTS`].
    pub fn new(sessions: Vec<SessionFacts>) -> Result<Self, TooManySessionsError> {
        if sessions.len() > MAX_LIST_RESULTS {
            return Err(TooManySessionsError);
        }
        Ok(Self(sessions))
    }

    /// The sessions.
    #[must_use]
    pub fn as_slice(&self) -> &[SessionFacts] {
        &self.0
    }

    /// How many there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// What came of resizing a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResizeResult {
    /// What the session is.
    pub session: SessionFacts,
    /// How large it now is.
    pub dimensions: Dimensions,
}

/// What came of signalling a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalResult {
    /// What the session is.
    pub session: SessionFacts,
    /// Which signal was sent.
    pub signal: Signal,
}

/// What came of closing a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseResult {
    /// What the session is.
    pub session: SessionFacts,
    /// How hard it was closed.
    pub policy: ClosePolicy,
}

/// Why something asked of a terminal session could not be done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StructuredErrorCode {
    /// The request was not one that could be answered.
    InvalidRequest,
    /// The path is outside the workspace.
    PathOutsideWorkspace,
    /// This host cannot run terminals.
    UnsupportedHost,
    /// There is no shell to run: none is configured, or the one named is
    /// relative or not one the runtime can start.
    ShellUnavailable,
    /// There is no pty to run it in.
    PtyUnavailable,
    /// Starting failed.
    StartupFailed,
    /// The child started and could not be identified.
    ProcessIdentityUnavailable,
    /// The host went away without saying what became of the session.
    SessionLost,
    /// There is no such session.
    SessionNotFound,
    /// The session is not in a state this can be asked of.
    InvalidLifecycle,
    /// The caller has no right to ask this.
    AuthorityDenied,
    /// The right the caller showed has been handed on to a later generation.
    AuthorityRetired,
    /// Somebody else holds the right to type.
    LeaseConflict,
    /// The output asked for is gone.
    CursorGap,
    /// The screen cannot be handed back.
    ScreenUnavailable,
    /// The two sides do not speak the same protocol.
    ProtocolIncompatible,
    /// There is no room for another one.
    CapacityExceeded,
    /// It was called off.
    Cancelled,
}

impl StructuredErrorCode {
    /// The name this code is written under.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::PathOutsideWorkspace => "path_outside_workspace",
            Self::UnsupportedHost => "unsupported_host",
            Self::ShellUnavailable => "shell_unavailable",
            Self::PtyUnavailable => "pty_unavailable",
            Self::StartupFailed => "startup_failed",
            Self::ProcessIdentityUnavailable => "process_identity_unavailable",
            Self::SessionLost => "session_lost",
            Self::SessionNotFound => "session_not_found",
            Self::InvalidLifecycle => "invalid_lifecycle",
            Self::AuthorityDenied => "authority_denied",
            Self::AuthorityRetired => "authority_retired",
            Self::LeaseConflict => "lease_conflict",
            Self::CursorGap => "cursor_gap",
            Self::ScreenUnavailable => "screen_unavailable",
            Self::ProtocolIncompatible => "protocol_incompatible",
            Self::CapacityExceeded => "capacity_exceeded",
            Self::Cancelled => "cancelled",
        }
    }
}

/// A refusal, and enough about it to say what to do next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredError {
    /// What was being asked.
    pub action: Action,
    /// Why it could not be done.
    pub code: StructuredErrorCode,
    /// Which session, when it was about one.
    pub session_id: Option<SessionId>,
    /// Whether asking again might work.
    pub retryable: bool,
}

/// What came of one thing asked of a terminal session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionResult {
    /// A session was opened.
    Start(Box<StartResult>),
    /// Output was read.
    Read(Box<ReadResult>),
    /// A screen was read.
    Screen(Box<ScreenResult>),
    /// Something was typed.
    Write(Box<WriteResult>),
    /// A wait finished.
    Wait(Box<WaitResult>),
    /// A session was read.
    Inspect(Box<InspectResult>),
    /// The sessions were named.
    List(ListResult),
    /// A session was resized.
    Resize(Box<ResizeResult>),
    /// A session was signalled.
    Signal(Box<SignalResult>),
    /// A session was closed.
    Close(Box<CloseResult>),
}

impl ActionResult {
    /// Which action this answers.
    #[must_use]
    pub const fn action(&self) -> Action {
        match self {
            Self::Start(_) => Action::Start,
            Self::Read(_) => Action::Read,
            Self::Screen(_) => Action::Screen,
            Self::Write(_) => Action::Write,
            Self::Wait(_) => Action::Wait,
            Self::Inspect(_) => Action::Inspect,
            Self::List(_) => Action::List,
            Self::Resize(_) => Action::Resize,
            Self::Signal(_) => Action::Signal,
            Self::Close(_) => Action::Close,
        }
    }
}

/// What came back, whether or not it could be done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionOutcome {
    /// It was done, and this is what came of it.
    Success(ActionResult),
    /// It was not done, and this is why.
    Failure(StructuredError),
}

impl ActionOutcome {
    /// Which action this answers.
    #[must_use]
    pub const fn action(&self) -> Action {
        match self {
            Self::Success(success) => success.action(),
            Self::Failure(failure) => failure.action,
        }
    }
}

/// A byte slice is written as a string when the bytes are text and as an array
/// of numbers when they are not, so what a read carries decides its own shape.
mod output_bytes;

/// A session as it is written down, which is eleven fields lying side by side
/// rather than four of them gathered into the position they describe.
#[derive(Serialize, Deserialize)]
struct SessionFactsWire {
    session_id: SessionId,
    lifecycle: Lifecycle,
    attention: AttentionState,
    backend: Backend,
    persistence: PersistenceLevel,
    #[serde(default = "default_model_managed")]
    model_managed: bool,
    #[serde(default)]
    timed_out: bool,
    output_cursor: RawCursor,
    unread_range: Option<RawRange>,
    raw_gap: Option<RawGap>,
    screen_recovery: ScreenRecovery,
    next_actions: AllowedControls,
}

const fn default_model_managed() -> bool {
    true
}

impl TryFrom<SessionFactsWire> for SessionFacts {
    type Error = InvalidOutputPositionError;

    fn try_from(wire: SessionFactsWire) -> Result<Self, Self::Error> {
        Ok(Self {
            session_id: wire.session_id,
            lifecycle: wire.lifecycle,
            attention: wire.attention,
            backend: wire.backend,
            persistence: wire.persistence,
            model_managed: wire.model_managed,
            timed_out: wire.timed_out,
            output: OutputPosition::new(
                wire.output_cursor,
                wire.unread_range,
                wire.raw_gap,
                wire.screen_recovery,
            )?,
            next_actions: wire.next_actions,
        })
    }
}

impl From<SessionFacts> for SessionFactsWire {
    fn from(facts: SessionFacts) -> Self {
        Self {
            session_id: facts.session_id,
            lifecycle: facts.lifecycle,
            attention: facts.attention,
            backend: facts.backend,
            persistence: facts.persistence,
            model_managed: facts.model_managed,
            timed_out: facts.timed_out,
            output_cursor: facts.output.cursor(),
            unread_range: facts.output.unread_range(),
            raw_gap: facts.output.raw_gap(),
            screen_recovery: facts.output.screen_recovery(),
            next_actions: facts.next_actions,
        }
    }
}

/// A read as it is written down, which is a session, some output and no
/// promise that the output is output the session wrote.
#[derive(Serialize, Deserialize)]
struct ReadResultWire {
    session: SessionFacts,
    #[serde(with = "output_bytes")]
    output: Vec<u8>,
    raw_range: Option<RawRange>,
}

impl TryFrom<ReadResultWire> for ReadResult {
    type Error = InvalidReadResultError;

    fn try_from(wire: ReadResultWire) -> Result<Self, Self::Error> {
        Self::new(wire.session, wire.output, wire.raw_range)
    }
}

impl From<ReadResult> for ReadResultWire {
    fn from(result: ReadResult) -> Self {
        Self {
            session: result.session,
            output: result.output,
            raw_range: result.raw_range,
        }
    }
}

/// A write as it is written down, which is a count and no promise that a write
/// could have carried that many bytes.
#[derive(Serialize, Deserialize)]
struct WriteResultWire {
    session: SessionFacts,
    accepted_bytes: u32,
}

impl TryFrom<WriteResultWire> for WriteResult {
    type Error = TooManyAcceptedBytesError;

    fn try_from(wire: WriteResultWire) -> Result<Self, Self::Error> {
        Self::new(wire.session, wire.accepted_bytes)
    }
}

impl From<WriteResult> for WriteResultWire {
    fn from(result: WriteResult) -> Self {
        Self {
            session: result.session,
            accepted_bytes: result.accepted_bytes,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
enum InvalidReturnOutcomeWireError {
    #[error("a child ends with a status between zero and two hundred and fifty five")]
    ExitStatusOutOfRange,
    #[error("a child is killed by a signal between one and two hundred and fifty five")]
    SignalOutOfRange,
}

/// Why waiting stopped, as it is written down.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReturnOutcomeWire {
    Started {},
    ConditionMet {},
    SafetyCeiling {},
    Cancelled {},
    Exited(i32),
    Signal(u32),
}

impl TryFrom<ReturnOutcomeWire> for ReturnOutcome {
    type Error = InvalidReturnOutcomeWireError;

    fn try_from(wire: ReturnOutcomeWire) -> Result<Self, Self::Error> {
        Ok(match wire {
            ReturnOutcomeWire::Started {} => Self::Started,
            ReturnOutcomeWire::ConditionMet {} => Self::ConditionMet,
            ReturnOutcomeWire::SafetyCeiling {} => Self::SafetyCeiling,
            ReturnOutcomeWire::Cancelled {} => Self::Cancelled,
            ReturnOutcomeWire::Exited(status) => {
                Self::Exited(u8::try_from(status).map_err(|_| Self::Error::ExitStatusOutOfRange)?)
            }
            ReturnOutcomeWire::Signal(signal) => Self::Signal(
                u8::try_from(signal)
                    .ok()
                    .and_then(NonZeroU8::new)
                    .ok_or(Self::Error::SignalOutOfRange)?,
            ),
        })
    }
}

impl From<ReturnOutcome> for ReturnOutcomeWire {
    fn from(outcome: ReturnOutcome) -> Self {
        match outcome {
            ReturnOutcome::Started => Self::Started {},
            ReturnOutcome::ConditionMet => Self::ConditionMet {},
            ReturnOutcome::SafetyCeiling => Self::SafetyCeiling {},
            ReturnOutcome::Cancelled => Self::Cancelled {},
            ReturnOutcome::Exited(status) => Self::Exited(i32::from(status)),
            ReturnOutcome::Signal(signal) => Self::Signal(u32::from(signal.get())),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct ListResultWire {
    sessions: Vec<SessionFacts>,
}

impl TryFrom<ListResultWire> for ListResult {
    type Error = TooManySessionsError;

    fn try_from(wire: ListResultWire) -> Result<Self, Self::Error> {
        Self::new(wire.sessions)
    }
}

impl From<ListResult> for ListResultWire {
    fn from(result: ListResult) -> Self {
        Self { sessions: result.0 }
    }
}

#[cfg(test)]
mod tests;
