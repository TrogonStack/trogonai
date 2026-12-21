//! Where a bracketed paste ends, and what of it is worth keeping.
//!
//! What follows a completed marker in the same read is never input. A terminal
//! that framed the paste has nothing more to say in that read, so anything that
//! follows was either typed by a person racing the paste or written by
//! something imitating a paste, and neither is text to run unasked. The paste
//! is still delivered; those bytes are only counted, so the caller can say that
//! they were ignored.
//!
//! The bytes themselves are filtered as they arrive rather than afterwards,
//! because a paste can be megabytes long and the filter is what bounds it. Only
//! the composer keeps the whole thing; a prompt's field is held to a far smaller
//! limit, and while a decision prompt is showing the bytes are counted and
//! dropped, since the marker still has to be found before the terminal is
//! anyone else's again.

use trogonai_harness_host::Tracer;
use trogonai_harness_host::trace_log;

use crate::constants::{ESCAPE, PASTE_END_MARKER};
use crate::scalar::Owner;

/// Where a paste's bytes are going.
///
/// The three that name a field are [`Owner`], the same one a keystroke carries, and the two
/// that do not are the absence of a destination and [`Self::Nowhere`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Destination {
    /// A field, which keeps the bytes it accepts.
    Field(Owner),
    /// Nowhere: a decision prompt is showing, so the bytes are counted to find
    /// the end marker and then dropped.
    Nowhere,
    /// An authorization code typed during login, which must be zeroed after use.
    AuthCode,
}

/// How many bytes a paste may keep, by where it is going.
///
/// The composer holds a whole file; a prompt holds an answer. The gap between
/// the two is deliberate, and it is the reason a paste aimed at a modal is
/// refused long before memory is anywhere near a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InputLimits {
    composer_bytes: usize,
    decision_bytes: usize,
}

impl InputLimits {
    /// What the runtime runs with: eight mebibytes into the composer, four kibibytes
    /// into anything else.
    pub const DEFAULT: Self = Self {
        composer_bytes: 8 * 1024 * 1024,
        decision_bytes: 4096,
    };

    /// One limit for every destination.
    #[must_use]
    pub const fn single(max_bytes: usize) -> Self {
        Self {
            composer_bytes: max_bytes,
            decision_bytes: max_bytes,
        }
    }

    /// The ceiling for a paste going to `destination`.
    #[must_use]
    pub const fn for_destination(self, destination: Destination) -> usize {
        match destination {
            Destination::Field(Owner::Composer) => self.composer_bytes,
            Destination::Field(Owner::QuestionFreeform | Owner::ApprovalAmendment)
            | Destination::Nowhere
            | Destination::AuthCode => self.decision_bytes,
        }
    }

    /// The composer's ceiling.
    #[must_use]
    pub const fn composer_bytes(self) -> usize {
        self.composer_bytes
    }

    /// The ceiling for everything that is not the composer.
    #[must_use]
    pub const fn decision_bytes(self) -> usize {
        self.decision_bytes
    }
}

impl Default for InputLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Which field a paste was being assembled for, and what went wrong after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FinalizeFailure<'name> {
    owner: Owner,
    error_name: &'name str,
}

impl<'name> FinalizeFailure<'name> {
    /// A failure delivering a paste to `owner`, named by `error_name`.
    #[must_use]
    pub const fn new(owner: Owner, error_name: &'name str) -> Self {
        Self { owner, error_name }
    }
}

/// Why a capture is being thrown away.
///
/// Every one of these loses text somebody pasted, so every one of them is
/// traced. A paste that vanishes with no record is indistinguishable from a
/// terminal that never sent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResetReason<'name> {
    /// A decision prompt took the terminal while the paste was arriving.
    DecisionPromptActive,
    /// The session was reset under it.
    SessionReset,
    /// The runtime is going away.
    Shutdown,
    /// The field refused what was delivered to it.
    FinalizeFailed(FinalizeFailure<'name>),
    /// More was pasted than the destination holds.
    InputLimit(Owner),
    /// What was captured is not text.
    InvalidUtf8,
    /// A new paste began while the last one was still held.
    NewPasteStaleState,
}

impl ResetReason<'_> {
    const fn name(self) -> &'static str {
        match self {
            Self::DecisionPromptActive => "decision_prompt_active",
            Self::SessionReset => "session_reset",
            Self::Shutdown => "shutdown",
            Self::FinalizeFailed(_) => "finalize_failed",
            Self::InputLimit(_) => "input_limit",
            Self::InvalidUtf8 => "invalid_utf8",
            Self::NewPasteStaleState => "new_paste_stale_state",
        }
    }
}

/// How far the end marker has got, and whether anything came after it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Boundary {
    /// Still inside the paste.
    #[default]
    Capturing,
    /// The end marker completed and nothing has followed it yet.
    EndCandidate,
}

/// What to do with a capture now that a read has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Settlement {
    /// Nothing yet: the paste is still arriving.
    Unsettled,
    /// Deliver what was captured.
    Finish(Finish),
}

/// How much of a read was ignored for arriving right behind the end marker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DroppedSuffixBytes(usize);

impl DroppedSuffixBytes {
    /// A count of `bytes` ignored bytes.
    #[must_use]
    pub const fn new(bytes: usize) -> Self {
        Self(bytes)
    }

    /// The number of bytes ignored.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }

    /// Whether anything was ignored.
    #[must_use]
    pub const fn any(self) -> bool {
        self.0 > 0
    }
}

/// A paste that ended in this read.
///
/// Bytes that followed its end marker in the same read are never input: they
/// may be clipboard content after an end marker embedded in the paste, so they
/// are only counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Finish {
    /// What arrived behind the end marker and was ignored.
    pub dropped_suffix: DroppedSuffixBytes,
}

/// A bracketed paste as it arrives, byte by byte.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BracketedPaste {
    destination: Option<Destination>,
    boundary: Boundary,
    unsafe_suffix_bytes: usize,
    end_match_len: usize,
    end_candidate_buffer_len: usize,
    end_candidate_overflow_bytes: usize,
    overflow_bytes: usize,
    buffer_limit: usize,
    discarded_bytes: usize,
    buffer: Vec<u8>,
}

impl BracketedPaste {
    /// No paste arriving.
    #[must_use]
    pub fn new() -> Self {
        Self {
            buffer_limit: usize::MAX,
            ..Self::default()
        }
    }

    /// Whether a paste is being framed.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.destination.is_some()
    }

    /// Where the bytes are going, if anywhere.
    #[must_use]
    pub const fn destination(&self) -> Option<Destination> {
        self.destination
    }

    /// How far the end marker has got.
    #[must_use]
    pub const fn boundary(&self) -> Boundary {
        self.boundary
    }

    /// The bytes kept so far.
    ///
    /// Not text: a paste carries whatever the clipboard held, and whether it
    /// decodes is the question the caller asks before delivering it.
    #[must_use]
    pub fn captured(&self) -> &[u8] {
        &self.buffer
    }

    /// The bytes kept so far, to normalize in place before delivery.
    pub const fn captured_mut(&mut self) -> &mut Vec<u8> {
        &mut self.buffer
    }

    /// How many accepted bytes did not fit.
    #[must_use]
    pub const fn overflow_bytes(&self) -> usize {
        self.overflow_bytes
    }

    /// How much arrived after the end marker.
    #[must_use]
    pub const fn unsafe_suffix_bytes(&self) -> usize {
        self.unsafe_suffix_bytes
    }

    /// Starts framing a paste for `destination`, keeping at most `max_buffer_len`.
    ///
    /// Whatever was held is thrown away first and traced, because a second
    /// paste beginning while the first is still held means the first is never
    /// going to be delivered.
    pub fn begin(&mut self, tracer: &Tracer, destination: Destination, max_buffer_len: usize) {
        self.reset_with_trace(tracer, ResetReason::NewPasteStaleState);
        self.destination = Some(destination);
        self.buffer_limit = max_buffer_len;
    }

    /// Takes one byte of the paste.
    pub fn consume_byte(&mut self, byte: u8) {
        match self.boundary {
            Boundary::Capturing => {}
            Boundary::EndCandidate => {
                self.unsafe_suffix_bytes = self.unsafe_suffix_bytes.saturating_add(1);
                return;
            }
        }

        let Some(destination) = self.destination else {
            return;
        };
        match destination {
            Destination::Nowhere => {
                self.discarded_bytes = self.discarded_bytes.saturating_add(1);
            }
            Destination::Field(owner) => self.capture(owner, byte),
            Destination::AuthCode => self.capture_auth_code(byte),
        }

        if !self.advance_end_matcher(byte) {
            return;
        }

        match destination {
            Destination::Nowhere => {
                self.discarded_bytes = self.discarded_bytes.saturating_sub(PASTE_END_MARKER.len());
            }
            Destination::Field(_) | Destination::AuthCode => {
                self.buffer.truncate(self.end_candidate_buffer_len);
                self.overflow_bytes = self.end_candidate_overflow_bytes;
            }
        }
        self.end_match_len = 0;
        self.end_candidate_buffer_len = 0;
        self.end_candidate_overflow_bytes = 0;
        self.boundary = Boundary::EndCandidate;
    }

    /// What to do with the capture now that the read has ended.
    #[must_use]
    pub fn settle_delivery_epoch(&self) -> Settlement {
        if !self.is_active() {
            return Settlement::Unsettled;
        }
        match self.boundary {
            Boundary::Capturing => Settlement::Unsettled,
            Boundary::EndCandidate => Settlement::Finish(Finish {
                dropped_suffix: DroppedSuffixBytes::new(self.unsafe_suffix_bytes),
            }),
        }
    }

    /// How many bytes the destination has taken.
    #[must_use]
    pub fn byte_count(&self) -> usize {
        match self.destination {
            None => 0,
            Some(Destination::Nowhere) => self.discarded_bytes,
            Some(Destination::Field(_) | Destination::AuthCode) => self.buffer.len(),
        }
    }

    /// How many bytes were meant for the field, whether or not they fit.
    #[must_use]
    pub fn attempted_bytes(&self) -> usize {
        self.buffer.len().saturating_add(self.overflow_bytes)
    }

    /// Ends framing while keeping the captured bytes for the caller to deliver.
    pub const fn begin_handling(&mut self) {
        self.destination = None;
        self.boundary = Boundary::Capturing;
        self.unsafe_suffix_bytes = 0;
        self.end_match_len = 0;
        self.end_candidate_buffer_len = 0;
        self.end_candidate_overflow_bytes = 0;
    }

    /// Stops keeping bytes while still watching for the end marker.
    pub const fn continue_discarding(&mut self) {
        self.destination = Some(Destination::Nowhere);
        self.discarded_bytes = 0;
    }

    /// Clears a capture whose bytes were delivered.
    pub fn finish_handled(&mut self) {
        self.clear_retaining_capacity();
    }

    /// Clears an authorization-code capture and zeroes the retained capacity.
    pub fn finish_secret_handled(&mut self) {
        self.clear_retaining_capacity();
        zero_retained_capacity(&mut self.buffer);
    }

    /// Traces and clears an authorization-code capture, zeroing retained capacity.
    pub fn reset_secret_with_trace(&mut self, tracer: &Tracer, reason: ResetReason<'_>) {
        debug_assert!(self.destination == Some(Destination::AuthCode));
        self.reset_with_trace(tracer, reason);
    }

    /// Traces whatever is being thrown away, then clears the capture.
    pub fn reset_with_trace(&mut self, tracer: &Tracer, reason: ResetReason<'_>) {
        let clear_secret = self.destination == Some(Destination::AuthCode);
        match reason {
            ResetReason::FinalizeFailed(failure) => {
                if !self.buffer.is_empty() {
                    let label = label_for(Some(Destination::Field(failure.owner)));
                    let bytes = self.buffer.len();
                    let error_name = failure.error_name;
                    trace_log!(
                        tracer,
                        "input",
                        "{label} paste dropped bytes={bytes} reason=finalize_failed error={error_name}"
                    );
                }
            }
            ResetReason::InputLimit(owner) => {
                let bytes = if owner == Owner::Composer {
                    self.attempted_bytes()
                } else {
                    self.buffer.len()
                };
                let label = label_for(Some(Destination::Field(owner)));
                trace_log!(
                    tracer,
                    "input",
                    "{label} paste dropped bytes={bytes} reason=input_limit"
                );
            }
            ResetReason::InvalidUtf8 => {
                if !self.buffer.is_empty() {
                    let label = label_for(self.destination);
                    let bytes = self.buffer.len();
                    trace_log!(
                        tracer,
                        "input",
                        "{label} paste dropped bytes={bytes} reason=invalid_utf8"
                    );
                }
            }
            ResetReason::NewPasteStaleState => {
                if self.discarded_bytes > 0 {
                    let bytes = self.discarded_bytes;
                    trace_log!(
                        tracer,
                        "input",
                        "decision prompt paste dropped bytes={bytes} reason=new_paste_stale_state"
                    );
                }
                if !self.buffer.is_empty() {
                    let label = label_for(self.destination);
                    let bytes = self.buffer.len();
                    trace_log!(
                        tracer,
                        "input",
                        "{label} paste dropped bytes={bytes} reason=new_paste_stale_state"
                    );
                }
            }
            ResetReason::DecisionPromptActive | ResetReason::SessionReset | ResetReason::Shutdown => {
                let name = reason.name();
                match self.destination {
                    None => {}
                    Some(Destination::Nowhere) => {
                        let bytes = self.discarded_bytes;
                        trace_log!(
                            tracer,
                            "input",
                            "decision prompt paste dropped bytes={bytes} reason={name}"
                        );
                    }
                    Some(destination) if !self.buffer.is_empty() => {
                        let label = label_for(Some(destination));
                        let bytes = self.buffer.len();
                        trace_log!(tracer, "input", "{label} paste dropped bytes={bytes} reason={name}");
                    }
                    Some(_) => {}
                }
            }
        }

        self.clear_retaining_capacity();
        if clear_secret {
            zero_retained_capacity(&mut self.buffer);
        }
    }

    /// Traces a capture abandoned at shutdown and gives up the buffer.
    ///
    /// A destructor cannot be handed a tracer, so the last word about an abandoned paste is
    /// taken by value instead: the capture is gone either way, and this way it is recorded.
    pub fn shut_down(mut self, tracer: &Tracer) {
        self.reset_with_trace(tracer, ResetReason::Shutdown);
    }

    fn clear_retaining_capacity(&mut self) {
        self.destination = None;
        self.boundary = Boundary::Capturing;
        self.unsafe_suffix_bytes = 0;
        self.end_match_len = 0;
        self.end_candidate_buffer_len = 0;
        self.end_candidate_overflow_bytes = 0;
        self.overflow_bytes = 0;
        self.buffer_limit = usize::MAX;
        self.discarded_bytes = 0;
        self.buffer.clear();
    }

    fn capture(&mut self, owner: Owner, byte: u8) {
        if byte == ESCAPE {
            self.end_candidate_buffer_len = self.buffer.len();
            self.end_candidate_overflow_bytes = self.overflow_bytes;
        }
        let captured = if owner == Owner::QuestionFreeform && byte == b'\t' {
            b' '
        } else {
            byte
        };
        if !accepts(owner, captured) {
            return;
        }
        self.push_captured(captured);
    }

    fn capture_auth_code(&mut self, byte: u8) {
        if byte == ESCAPE {
            self.end_candidate_buffer_len = self.buffer.len();
            self.end_candidate_overflow_bytes = self.overflow_bytes;
        }
        if !is_printable(byte) {
            return;
        }
        self.push_captured(byte);
    }

    fn push_captured(&mut self, byte: u8) {
        if self.buffer.len() < self.buffer_limit {
            self.buffer.push(byte);
        } else {
            self.overflow_bytes = self.overflow_bytes.saturating_add(1);
        }
    }

    fn advance_end_matcher(&mut self, byte: u8) -> bool {
        if byte == ESCAPE {
            self.end_match_len = 1;
            return false;
        }
        if self.end_match_len == 0 {
            return false;
        }
        if PASTE_END_MARKER.get(self.end_match_len) != Some(&byte) {
            self.end_match_len = 0;
            return false;
        }
        self.end_match_len += 1;
        self.end_match_len == PASTE_END_MARKER.len()
    }
}

/// Whether `owner` keeps `byte` at all.
///
/// A paste is somebody else's bytes: a control character in the middle of one
/// is either a terminal sequence that would move the cursor or a key the field
/// never saw pressed. Only the line breaks and tabs a field can hold survive.
const fn is_printable(byte: u8) -> bool {
    byte >= 32 && byte != 127
}

const fn accepts(owner: Owner, byte: u8) -> bool {
    let printable = is_printable(byte);
    match owner {
        Owner::Composer | Owner::ApprovalAmendment => matches!(byte, b'\r' | b'\n' | b'\t') || printable,
        Owner::QuestionFreeform => matches!(byte, b'\r' | b'\n') || printable,
    }
}

fn zero_retained_capacity(buffer: &mut Vec<u8>) {
    let capacity = buffer.capacity();
    if capacity > 0 {
        buffer.resize(capacity, 0);
        buffer.clear();
    }
}

/// What a trace line calls a destination.
const fn label_for(destination: Option<Destination>) -> &'static str {
    match destination {
        None | Some(Destination::Field(Owner::Composer)) => "composer",
        Some(Destination::Nowhere) => "decision prompt",
        Some(Destination::Field(Owner::QuestionFreeform)) => "question freeform",
        Some(Destination::Field(Owner::ApprovalAmendment)) => "approval amendment",
        Some(Destination::AuthCode) => "authorization code",
    }
}

#[cfg(test)]
mod tests;
