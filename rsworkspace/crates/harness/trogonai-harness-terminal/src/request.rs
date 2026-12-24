//! What may be asked of a terminal session.
//!
//! - A command with nothing to wait for is refused. Here a command carries what
//!   its start waits for, so there is no way to write one that does not.
//! - A condition that is not immediate needs a ceiling. Here waiting for a
//!   condition carries the ceiling beside it.
//! - A write that acquires, releases or revokes the lease may carry no payload,
//!   and one that uses it must. Here the intent carries the payload when there
//!   is one.
//!
//! `OwnedActionRequest` has no counterpart: these types own what they carry.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use trogonai_harness_types::SessionId;

use crate::authority::{AuthorityClaim, AuthorityGrant, HolderProof, OwnerCatalogAuthorityClaim};
use crate::cursor::RawCursor;
use crate::input::{ClosePolicy, Signal, WritePayload};
use crate::lifecycle::{Action, Lifecycle};
use crate::render::Dimensions;
use crate::shell::{Backend, ReturnCondition, ShellSpec};
use crate::text::{AbsolutePath, AuthorityText, CommandText};

/// What starting a session waits for before it answers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StartWait {
    /// Answer as soon as the session is started.
    Started,
    /// Answer when this holds, or after this many milliseconds, whichever
    /// comes first.
    Until {
        /// What is being waited for.
        condition: ReturnCondition,
        /// How long to wait for it at the outside, in milliseconds.
        ceiling_ms: NonZeroU64,
    },
}

/// What a start actually runs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StartTarget {
    /// A shell, for somebody to type into.
    Shell {
        /// What starting waits for, when it waits for anything.
        wait: Option<StartWait>,
    },
    /// One command, and what starting it waits for.
    ///
    /// A command always carries a wait: running something and returning with
    /// nothing said about it is a question with no answer.
    Command {
        /// What to run.
        command: CommandText,
        /// What running it waits for.
        wait: StartWait,
    },
}

/// A read-only grant given to somebody who is not the person holding it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("only a person's own grant can be handed to the model read-only")]
pub struct NotAHumanGrantError;

/// The name [`NotAHumanGrantError`] had before every error type ended in `Error`.
pub type NotAHumanGrant = NotAHumanGrantError;

/// Persistence asked for on a session the grant does not describe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("this grant was issued for a different directory or a different backend")]
pub struct MisplacedPersistenceError;

/// The name [`MisplacedPersistenceError`] had before every error type ended in `Error`.
pub type MisplacedPersistence = MisplacedPersistenceError;

/// What makes a started session outlive the request that started it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StartPersistenceWire", into = "StartPersistenceWire")]
pub struct StartPersistence {
    grant: AuthorityGrant,
    proof: HolderProof,
}

impl StartPersistence {
    /// Persistence for a started session.
    #[must_use]
    pub const fn new(grant: AuthorityGrant, proof: HolderProof) -> Self {
        Self { grant, proof }
    }

    /// What the owner was given.
    #[must_use]
    pub const fn grant(&self) -> &AuthorityGrant {
        &self.grant
    }

    /// What says the grant is theirs.
    #[must_use]
    pub const fn proof(&self) -> HolderProof {
        self.proof
    }
}

/// A length of time asked for that no clock here can measure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a session runs for some length of time a millisecond clock can reach")]
pub struct InvalidSessionTimeoutError;

/// The name [`InvalidSessionTimeoutError`] had before every error type ended in `Error`.
pub type InvalidSessionTimeout = InvalidSessionTimeoutError;

/// How long a session may run before it is stopped for running too long.
///
/// The bound is what the type is for, so it is held here instead: a session that runs for no
/// time at all never starts, and one asked to run longer than a signed millisecond clock can
/// count has no deadline to reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "NonZeroU64", into = "NonZeroU64")]
pub struct SessionTimeout(NonZeroU64);

impl SessionTimeout {
    /// The longest a session may be asked to run for.
    pub const LONGEST_MS: u64 = i64::MAX as u64;

    /// A timeout of `millis`.
    ///
    /// # Errors
    ///
    /// [`InvalidSessionTimeoutError`] when `millis` is zero or past
    /// [`SessionTimeout::LONGEST_MS`].
    pub const fn new(millis: u64) -> Result<Self, InvalidSessionTimeoutError> {
        if millis > Self::LONGEST_MS {
            return Err(InvalidSessionTimeoutError);
        }
        match NonZeroU64::new(millis) {
            Some(millis) => Ok(Self(millis)),
            None => Err(InvalidSessionTimeoutError),
        }
    }

    /// How many milliseconds it is.
    #[must_use]
    pub const fn millis(self) -> u64 {
        self.0.get()
    }
}

impl TryFrom<NonZeroU64> for SessionTimeout {
    type Error = InvalidSessionTimeoutError;

    fn try_from(millis: NonZeroU64) -> Result<Self, Self::Error> {
        Self::new(millis.get())
    }
}

impl From<SessionTimeout> for NonZeroU64 {
    fn from(timeout: SessionTimeout) -> Self {
        timeout.0
    }
}

/// Open a terminal session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "StartRequestWire", into = "StartRequestWire")]
pub struct StartRequest {
    cwd: AbsolutePath,
    target: StartTarget,
    shell: ShellSpec,
    backend: Backend,
    timeout: Option<SessionTimeout>,
    dimensions: Option<Dimensions>,
    persistence: Option<StartPersistence>,
}

impl StartRequest {
    /// A start, if any persistence asked for is for this session.
    ///
    /// # Errors
    ///
    /// [`MisplacedPersistenceError`] when the grant was issued for a different
    /// working directory or a different backend. A grant is for one terminal,
    /// and a terminal is where it runs and what runs it.
    pub fn new(
        cwd: AbsolutePath,
        target: StartTarget,
        shell: ShellSpec,
        backend: Backend,
        timeout: Option<SessionTimeout>,
        dimensions: Option<Dimensions>,
        persistence: Option<StartPersistence>,
    ) -> Result<Self, MisplacedPersistenceError> {
        if let Some(persistence) = persistence.as_ref() {
            let principal = persistence.grant().principal();
            if principal.cwd.as_str() != cwd.as_str() || principal.backend != backend {
                return Err(MisplacedPersistenceError);
            }
        }
        Ok(Self {
            cwd,
            target,
            shell,
            backend,
            timeout,
            dimensions,
            persistence,
        })
    }

    /// Where the session runs.
    #[must_use]
    pub const fn cwd(&self) -> &AbsolutePath {
        &self.cwd
    }

    /// What it runs, and what starting it waits for.
    #[must_use]
    pub const fn target(&self) -> &StartTarget {
        &self.target
    }

    /// Which shell it runs under.
    #[must_use]
    pub const fn shell(&self) -> &ShellSpec {
        &self.shell
    }

    /// What runs the terminal.
    #[must_use]
    pub const fn backend(&self) -> Backend {
        self.backend
    }

    /// How long it may run, when a limit was asked for.
    #[must_use]
    pub const fn timeout(&self) -> Option<SessionTimeout> {
        self.timeout
    }

    /// How large the terminal starts, when a size was asked for.
    #[must_use]
    pub const fn dimensions(&self) -> Option<Dimensions> {
        self.dimensions
    }

    /// What makes it outlive this request.
    #[must_use]
    pub const fn persistence(&self) -> Option<&StartPersistence> {
        self.persistence.as_ref()
    }
}

/// Read what a session has written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadRequest {
    /// Which session.
    pub session_id: SessionId,
    /// Where the reader has got to.
    pub cursor: RawCursor,
    /// What says the reader may.
    pub authority: Option<AuthorityClaim>,
}

/// Read the screen a session is showing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenRequest {
    /// Which session.
    pub session_id: SessionId,
    /// What says the reader may.
    pub authority: Option<AuthorityClaim>,
}

/// Read what a session is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectRequest {
    /// Which session.
    pub session_id: SessionId,
    /// What says the reader may.
    pub authority: Option<AuthorityClaim>,
}

/// What a write asks of the right to type into a session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WriteIntent {
    /// Take the right to type, and type nothing yet.
    Acquire,
    /// Type this, with the right already held.
    Use(WritePayload),
    /// Give the right back.
    Release,
    /// Take the right away from whoever holds it.
    Revoke,
}

/// Write to a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WriteRequestWire", into = "WriteRequestWire")]
pub struct WriteRequest {
    /// Which session.
    pub session_id: SessionId,
    /// What the write asks of the lease, and what it types.
    pub intent: WriteIntent,
    /// What says the writer may.
    pub authority: Option<AuthorityClaim>,
}

/// Wait for a session to reach a condition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitRequest {
    /// Which session.
    pub session_id: SessionId,
    /// What is being waited for.
    pub return_when: ReturnCondition,
    /// How long to wait at the outside, in milliseconds.
    pub safety_ceiling_ms: NonZeroU64,
    /// What says the caller may.
    pub authority: Option<AuthorityClaim>,
}

/// Which of the terminal sessions to name.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ListFilters {
    /// Only sessions opened for this task.
    pub task_id: Option<AuthorityText>,
    /// Only sessions in this workspace.
    pub workspace_root: Option<AuthorityText>,
    /// Only sessions in this state.
    pub lifecycle: Option<Lifecycle>,
    /// Only sessions run by this backend.
    pub backend: Option<Backend>,
    /// What says the caller may see sessions that are not their own.
    pub owner_authority: Option<OwnerCatalogAuthorityClaim>,
}

/// Change a session's size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResizeRequest {
    /// Which session.
    pub session_id: SessionId,
    /// How large it becomes.
    pub dimensions: Dimensions,
    /// What says the caller may.
    pub authority: Option<AuthorityClaim>,
}

/// Send a signal to a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalRequest {
    /// Which session.
    pub session_id: SessionId,
    /// Which signal.
    pub signal: Signal,
    /// What says the caller may.
    pub authority: Option<AuthorityClaim>,
}

/// Close a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseRequest {
    /// Which session.
    pub session_id: SessionId,
    /// How hard to close it.
    pub policy: ClosePolicy,
    /// What says the caller may.
    pub authority: Option<AuthorityClaim>,
}

/// One thing asked of the terminal domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionRequest {
    /// Open a session.
    Start(Box<StartRequest>),
    /// Read what a session has written.
    Read(ReadRequest),
    /// Read the screen a session is showing.
    Screen(ScreenRequest),
    /// Write to a session.
    Write(WriteRequest),
    /// Wait for a session to reach a condition.
    Wait(WaitRequest),
    /// Read what a session is.
    Inspect(InspectRequest),
    /// Name the sessions there are.
    List(ListFilters),
    /// Change a session's size.
    Resize(ResizeRequest),
    /// Send a signal to a session.
    Signal(SignalRequest),
    /// Close a session.
    Close(CloseRequest),
}

impl ActionRequest {
    /// Which action this is asking for.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
enum InvalidRequestWireError {
    #[error("running a command and saying nothing about the answer is a question with no answer")]
    MissingReturnCondition,
    #[error("waiting for something that has not happened yet waits for some length of time")]
    MissingWaitCeiling,
    #[error("a write either types something or asks something of the lease")]
    MisplacedWritePayload,
    #[error(transparent)]
    NotAHumanGrantError(#[from] NotAHumanGrantError),
    #[error(transparent)]
    MisplacedPersistenceError(#[from] MisplacedPersistenceError),
}

/// Persistence as it is written down.
#[derive(Serialize, Deserialize)]
struct StartPersistenceWire {
    grant: AuthorityGrant,
    proof: HolderProof,
}

impl From<StartPersistenceWire> for StartPersistence {
    fn from(wire: StartPersistenceWire) -> Self {
        Self::new(wire.grant, wire.proof)
    }
}

impl From<StartPersistence> for StartPersistenceWire {
    fn from(persistence: StartPersistence) -> Self {
        Self {
            grant: persistence.grant,
            proof: persistence.proof,
        }
    }
}

/// A start as it is written down, which is what to run and what to wait for
/// lying side by side rather than one carrying the other.
#[derive(Serialize, Deserialize)]
struct StartRequestWire {
    cwd: AbsolutePath,
    command: Option<CommandText>,
    shell: ShellSpec,
    backend: Backend,
    return_when: Option<ReturnCondition>,
    wait_ceiling_ms: Option<NonZeroU64>,
    timeout_ms: Option<SessionTimeout>,
    dimensions: Option<Dimensions>,
    persistence: Option<StartPersistence>,
}

impl TryFrom<StartRequestWire> for StartRequest {
    type Error = InvalidRequestWireError;

    fn try_from(wire: StartRequestWire) -> Result<Self, Self::Error> {
        let wait = read_start_wait(wire.return_when, wire.wait_ceiling_ms)?;
        let target = match wire.command {
            Some(command) => StartTarget::Command {
                command,
                wait: wait.ok_or(InvalidRequestWireError::MissingReturnCondition)?,
            },
            None => StartTarget::Shell { wait },
        };
        Ok(Self::new(
            wire.cwd,
            target,
            wire.shell,
            wire.backend,
            wire.timeout_ms,
            wire.dimensions,
            wire.persistence,
        )?)
    }
}

/// A ceiling beside a condition that is already true bounds nothing, and the
/// reference accepts one; here a wait that answers at once has nowhere to put
/// it, so it is read and let go.
fn read_start_wait(
    return_when: Option<ReturnCondition>,
    wait_ceiling_ms: Option<NonZeroU64>,
) -> Result<Option<StartWait>, InvalidRequestWireError> {
    let Some(condition) = return_when else {
        return Ok(None);
    };
    if condition.is_immediate() {
        return Ok(Some(StartWait::Started));
    }
    let ceiling_ms = wait_ceiling_ms.ok_or(InvalidRequestWireError::MissingWaitCeiling)?;
    Ok(Some(StartWait::Until { condition, ceiling_ms }))
}

impl From<StartRequest> for StartRequestWire {
    fn from(request: StartRequest) -> Self {
        let (command, wait) = match request.target {
            StartTarget::Shell { wait } => (None, wait),
            StartTarget::Command { command, wait } => (Some(command), Some(wait)),
        };
        let (return_when, wait_ceiling_ms) = match wait {
            None => (None, None),
            Some(StartWait::Started) => (Some(ReturnCondition::Started), None),
            Some(StartWait::Until { condition, ceiling_ms }) => (Some(condition), Some(ceiling_ms)),
        };
        Self {
            cwd: request.cwd,
            command,
            shell: request.shell,
            backend: request.backend,
            return_when,
            wait_ceiling_ms,
            timeout_ms: request.timeout,
            dimensions: request.dimensions,
            persistence: request.persistence,
        }
    }
}

/// A write as it is written down, which is what it asks of the lease and what
/// it types lying side by side rather than one carrying the other.
#[derive(Serialize, Deserialize)]
struct WriteRequestWire {
    session_id: SessionId,
    payload: Option<WritePayload>,
    lease: WriteLeaseIntentWire,
    authority: Option<AuthorityClaim>,
}

/// What a write asks of the lease, apart from what it types.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WriteLeaseIntentWire {
    Acquire,
    Use,
    Release,
    Revoke,
}

impl TryFrom<WriteRequestWire> for WriteRequest {
    type Error = InvalidRequestWireError;

    fn try_from(wire: WriteRequestWire) -> Result<Self, Self::Error> {
        let intent = match (wire.lease, wire.payload) {
            (WriteLeaseIntentWire::Use, Some(payload)) => WriteIntent::Use(payload),
            (WriteLeaseIntentWire::Acquire, None) => WriteIntent::Acquire,
            (WriteLeaseIntentWire::Release, None) => WriteIntent::Release,
            (WriteLeaseIntentWire::Revoke, None) => WriteIntent::Revoke,
            _ => return Err(InvalidRequestWireError::MisplacedWritePayload),
        };
        Ok(Self {
            session_id: wire.session_id,
            intent,
            authority: wire.authority,
        })
    }
}

impl From<WriteRequest> for WriteRequestWire {
    fn from(request: WriteRequest) -> Self {
        let (lease, payload) = match request.intent {
            WriteIntent::Acquire => (WriteLeaseIntentWire::Acquire, None),
            WriteIntent::Use(payload) => (WriteLeaseIntentWire::Use, Some(payload)),
            WriteIntent::Release => (WriteLeaseIntentWire::Release, None),
            WriteIntent::Revoke => (WriteLeaseIntentWire::Revoke, None),
        };
        Self {
            session_id: request.session_id,
            payload,
            lease,
            authority: request.authority,
        }
    }
}

#[cfg(test)]
mod tests;
