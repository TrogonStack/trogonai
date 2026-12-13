//! Asking the terminal where its cursor is while the person keeps typing.
//!
//! The measurement is a request the terminal answers on the same stream the
//! keyboard arrives on, so every byte typed while an answer is outstanding
//! has to be told apart from the answer and handed on untouched. A reply to
//! the private query is shaped exactly like the sequence a terminal sends for
//! F3 with a modifier held, which is why the probe asks twice, at columns 1
//! and 2, and only treats an adjacent matching pair as its own.
//!
//! The bound is the same either way, the buffer each one indexes.

pub use crate::constants::{
    CONFIRMATION_TAG_COLUMN, CURSOR_PROBE_RESPONSE_IDLE_TIMEOUT as RESPONSE_IDLE_TIMEOUT, FIRST_TAG_COLUMN,
};
use crate::constants::{
    CURSOR_PROBE_MAX_CANDIDATE_BYTES as MAX_CANDIDATE_BYTES, MAX_DEFERRED_BYTES, MAX_FORWARD_BYTES, MAX_RESPONSE_BYTES,
};
use core::time::Duration;

/// Where the cursor sits, counting from one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Position {
    row: u16,
    col: u16,
}

impl Position {
    /// The top-left cell.
    pub const HOME: Self = Self { row: 1, col: 1 };

    /// A position, unless either coordinate is zero.
    #[must_use]
    pub const fn new(row: u16, col: u16) -> Option<Self> {
        if row == 0 || col == 0 {
            return None;
        }
        Some(Self { row, col })
    }

    /// Which row the cursor sits on.
    #[must_use]
    pub const fn row(self) -> u16 {
        self.row
    }

    /// Which column the cursor sits on.
    #[must_use]
    pub const fn col(self) -> u16 {
        self.col
    }
}

/// Why the terminal response did not yield a usable cursor position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ResponseParseError {
    /// No cursor report was anywhere in the bytes read back.
    #[error("CursorPositionUnavailable")]
    CursorPositionUnavailable,
}

/// Which of the two cursor report shapes a terminal was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    /// `\x1b[?6n`, answered with a `?` after the introducer.
    Private,
    /// `\x1b[6n`, answered with the plain shape a modified F3 also has.
    AnsiTagged,
}

/// Bytes that turned out to be the person typing, to be handed on in the
/// order they arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForwardBytes {
    storage: [u8; MAX_FORWARD_BYTES],
    len: usize,
}

impl Default for ForwardBytes {
    fn default() -> Self {
        Self {
            storage: [0; MAX_FORWARD_BYTES],
            len: 0,
        }
    }
}

impl ForwardBytes {
    /// The bytes to hand on.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.storage[..self.len]
    }

    fn push_slice(&mut self, bytes: &[u8]) {
        self.storage[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
    }

    fn push(&mut self, byte: u8) {
        self.storage[self.len] = byte;
        self.len += 1;
    }
}

/// What one byte of input turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedResult {
    /// Part of something that may still become a cursor report.
    Pending,
    /// The person typing, to be handed on.
    Forward(ForwardBytes),
    /// The measurement, finished.
    Position(Position),
    /// A reply that arrived after the measurement was given up on.
    LateResponse,
}

/// What the passage of time did to an outstanding measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PollResult {
    /// Nothing yet.
    Nothing,
    /// The terminal did not answer, so the measurement is given up on.
    ProbeTimedOut,
    /// Long enough has passed that a reply is no longer expected at all.
    LateWindowExpired,
}

/// A cursor query cannot begin while another query still owns the input stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum BeginError {
    /// A measurement is already outstanding, or bytes from the last one are
    /// still on their way back to the person.
    #[error("CursorProbeBusy")]
    CursorProbeBusy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Idle,
    Waiting,
    DiscardingLate,
    WaitingForPasteEnd,
    DiscardingLateForPasteEnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateStatus {
    Prefix,
    Complete(Position),
    Invalid,
}

/// Where a cursor report's parameters begin.
///
/// `csiParameterStart` returns an optional `usize` and uses `null` for "still a prefix" and `maxInt(usize)` for "not a cursor report at all", which every caller has to remember to check for; naming the three answers means they cannot be confused for an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CsiParameterStart {
    Prefix,
    Invalid,
    At(usize),
}

/// One measurement's worth of state, sitting between the terminal and
/// whatever reads the keyboard.
#[derive(Debug, Clone)]
pub struct Parser {
    mode: Mode,
    protocol: Protocol,
    deadline: Duration,
    candidate: [u8; MAX_CANDIDATE_BYTES],
    candidate_len: usize,
    pending_response: [u8; MAX_RESPONSE_BYTES],
    pending_response_len: usize,
    pending_position: Option<Position>,
    deferred: [u8; MAX_DEFERRED_BYTES],
    deferred_start: usize,
    deferred_len: usize,
    deferred_input_in_flight: bool,
}

impl Default for Parser {
    fn default() -> Self {
        Self {
            mode: Mode::Idle,
            protocol: Protocol::Private,
            deadline: Duration::ZERO,
            candidate: [0; MAX_CANDIDATE_BYTES],
            candidate_len: 0,
            pending_response: [0; MAX_RESPONSE_BYTES],
            pending_response_len: 0,
            pending_position: None,
            deferred: [0; MAX_DEFERRED_BYTES],
            deferred_start: 0,
            deferred_len: 0,
            deferred_input_in_flight: false,
        }
    }
}

impl Parser {
    /// Starts a measurement, to be answered by `deadline`.
    ///
    /// # Errors
    ///
    /// Returns [`BeginError::CursorProbeBusy`] when [`Parser::can_begin`] is
    /// false.
    pub fn begin(&mut self, protocol: Protocol, deadline: Duration) -> Result<(), BeginError> {
        if !self.can_begin() {
            return Err(BeginError::CursorProbeBusy);
        }
        self.mode = Mode::Waiting;
        self.protocol = protocol;
        self.deadline = deadline;
        self.candidate_len = 0;
        self.pending_response_len = 0;
        self.pending_position = None;
        Ok(())
    }

    /// Gives up on the measurement, keeping whatever was typed into it.
    pub fn cancel(&mut self) {
        self.defer_probe_bytes();
        self.mode = Mode::Idle;
        self.deadline = Duration::ZERO;
    }

    /// Whether a measurement can be started right now.
    #[must_use]
    pub fn can_begin(&self) -> bool {
        self.mode == Mode::Idle && self.deferred_start == self.deferred_len && !self.deferred_input_in_flight
    }

    /// Whether input has to come through [`Parser::feed`] rather than
    /// straight to whatever reads the keyboard.
    #[must_use]
    pub fn intercepts_input(&self) -> bool {
        self.mode != Mode::Idle
    }

    /// Whether the probe is holding bytes that have not reached the person
    /// yet.
    #[must_use]
    pub fn has_pending_input(&self) -> bool {
        self.candidate_len > 0
            || self.pending_response_len > 0
            || self.deferred_start < self.deferred_len
            || self.deferred_input_in_flight
    }

    /// Pushes the deadline out, because the timeout measures silence rather
    /// than how long the whole read took.
    pub fn note_input_activity(&mut self, now: Duration) {
        match self.mode {
            Mode::Waiting | Mode::DiscardingLate => self.deadline = idle_deadline(now),
            Mode::Idle | Mode::WaitingForPasteEnd | Mode::DiscardingLateForPasteEnd => {}
        }
    }

    /// Stops the clock for the length of a paste, which can carry
    /// arbitrarily many bytes shaped like a reply.
    ///
    /// Returns whether an outstanding measurement was the thing interrupted.
    pub fn suspend_for_paste(&mut self) -> bool {
        let interrupted_measurement = match self.mode {
            Mode::Idle | Mode::WaitingForPasteEnd | Mode::DiscardingLateForPasteEnd => {
                return false;
            }
            Mode::Waiting => {
                self.mode = Mode::WaitingForPasteEnd;
                true
            }
            Mode::DiscardingLate => {
                self.mode = Mode::DiscardingLateForPasteEnd;
                false
            }
        };
        self.deadline = Duration::ZERO;
        interrupted_measurement
    }

    /// Starts the clock again once the paste ends.
    ///
    /// Returns whether an outstanding measurement was the thing resumed.
    pub fn resume_after_paste(&mut self, now: Duration) -> bool {
        let resumed_measurement = match self.mode {
            Mode::WaitingForPasteEnd => {
                self.mode = Mode::Waiting;
                true
            }
            Mode::DiscardingLateForPasteEnd => {
                self.mode = Mode::DiscardingLate;
                false
            }
            Mode::Idle | Mode::Waiting | Mode::DiscardingLate => return false,
        };
        self.deadline = idle_deadline(now);
        resumed_measurement
    }

    /// What the passage of time did to an outstanding measurement.
    pub fn poll(&mut self, now: Duration) -> PollResult {
        let waiting_for_response = match self.mode {
            Mode::Waiting => true,
            Mode::DiscardingLate => false,
            Mode::Idle | Mode::WaitingForPasteEnd | Mode::DiscardingLateForPasteEnd => {
                return PollResult::Nothing;
            }
        };
        if now < self.deadline {
            return PollResult::Nothing;
        }
        self.defer_probe_bytes();
        if waiting_for_response {
            self.mode = Mode::DiscardingLate;
            self.deadline = idle_deadline(now);
            PollResult::ProbeTimedOut
        } else {
            self.mode = Mode::Idle;
            self.deadline = Duration::ZERO;
            PollResult::LateWindowExpired
        }
    }

    /// Gives up on an outstanding measurement without waiting for its
    /// deadline, and returns whether there was one.
    pub fn expire(&mut self, now: Duration) -> bool {
        if self.mode != Mode::Waiting {
            return false;
        }
        self.defer_probe_bytes();
        self.mode = Mode::DiscardingLate;
        self.deadline = idle_deadline(now);
        true
    }

    /// What one byte of input turned out to be.
    pub fn feed(&mut self, byte: u8) -> FeedResult {
        if !self.intercepts_input() {
            return forward_byte(byte);
        }
        self.feed_candidate(byte)
    }

    /// The next byte the probe held back, to be handed to whatever reads the
    /// keyboard as though it had just arrived.
    pub fn take_deferred_byte(&mut self) -> Option<u8> {
        debug_assert!(!self.deferred_input_in_flight);
        if self.deferred_start >= self.deferred_len {
            return None;
        }
        let byte = self.deferred[self.deferred_start];
        self.deferred_start += 1;
        if self.deferred_start == self.deferred_len {
            self.deferred_start = 0;
            self.deferred_len = 0;
        }
        self.deferred_input_in_flight = true;
        Some(byte)
    }

    /// Marks the byte last taken as delivered, and says whether one was
    /// outstanding.
    pub fn consume_deferred_input_dispatch(&mut self) -> bool {
        let in_flight = self.deferred_input_in_flight;
        self.deferred_input_in_flight = false;
        in_flight
    }

    fn feed_candidate(&mut self, byte: u8) -> FeedResult {
        if self.candidate_len == self.candidate.len() {
            return self.forward_overflow(byte);
        }
        self.candidate[self.candidate_len] = byte;
        self.candidate_len += 1;

        let status = classify_candidate(&self.candidate[..self.candidate_len], self.protocol);
        match status {
            CandidateStatus::Prefix => FeedResult::Pending,
            CandidateStatus::Complete(position) => self.handle_position(position),
            CandidateStatus::Invalid => self.forward_invalid_candidate(self.protocol),
        }
    }

    fn handle_position(&mut self, position: Position) -> FeedResult {
        if let Some(first) = self.pending_position {
            if position.row() == first.row() && position.col() == CONFIRMATION_TAG_COLUMN {
                self.candidate_len = 0;
                return self.complete(first);
            }

            let mut forwarded = ForwardBytes::default();
            forwarded.push_slice(&self.pending_response[..self.pending_response_len]);
            self.pending_response_len = 0;
            self.pending_position = None;

            if position.col() == FIRST_TAG_COLUMN {
                self.store_pending_position(position);
            } else {
                forwarded.push_slice(&self.candidate[..self.candidate_len]);
                self.candidate_len = 0;
            }
            return FeedResult::Forward(forwarded);
        }

        if position.col() != FIRST_TAG_COLUMN {
            return self.forward_invalid_candidate(self.protocol);
        }
        self.store_pending_position(position);
        FeedResult::Pending
    }

    fn store_pending_position(&mut self, position: Position) {
        debug_assert!(self.candidate_len <= self.pending_response.len());
        let candidate = self.candidate;
        self.pending_response[..self.candidate_len].copy_from_slice(&candidate[..self.candidate_len]);
        self.pending_response_len = self.candidate_len;
        self.pending_position = Some(position);
        self.candidate_len = 0;
    }

    fn complete(&mut self, position: Position) -> FeedResult {
        let prior_mode = self.mode;
        self.candidate_len = 0;
        self.pending_response_len = 0;
        self.pending_position = None;
        self.mode = Mode::Idle;
        self.deadline = Duration::ZERO;
        if matches!(prior_mode, Mode::Waiting | Mode::WaitingForPasteEnd) {
            FeedResult::Position(position)
        } else {
            FeedResult::LateResponse
        }
    }

    fn forward_invalid_candidate(&mut self, protocol: Protocol) -> FeedResult {
        let candidate = self.candidate;
        let bytes = &candidate[..self.candidate_len];
        let suffix_start = prefix_suffix_start(bytes, protocol);
        let forward_len = suffix_start.unwrap_or(bytes.len());

        let mut forwarded = ForwardBytes::default();
        if self.pending_response_len > 0 {
            forwarded.push_slice(&self.pending_response[..self.pending_response_len]);
            self.pending_response_len = 0;
            self.pending_position = None;
        }
        forwarded.push_slice(&bytes[..forward_len]);

        if let Some(start) = suffix_start {
            self.candidate.copy_within(start..self.candidate_len, 0);
            self.candidate_len -= start;
        } else {
            self.candidate_len = 0;
        }

        FeedResult::Forward(forwarded)
    }

    fn forward_overflow(&mut self, byte: u8) -> FeedResult {
        let mut forwarded = ForwardBytes::default();
        if self.pending_response_len > 0 {
            forwarded.push_slice(&self.pending_response[..self.pending_response_len]);
            self.pending_response_len = 0;
            self.pending_position = None;
        }
        forwarded.push_slice(&self.candidate[..self.candidate_len]);
        forwarded.push(byte);
        self.candidate_len = 0;
        FeedResult::Forward(forwarded)
    }

    fn defer_probe_bytes(&mut self) {
        if self.pending_response_len == 0 && self.candidate_len == 0 {
            return;
        }
        debug_assert_eq!(self.deferred_start, self.deferred_len);
        let response_len = self.pending_response_len;
        let candidate_len = self.candidate_len;
        let pending_response = self.pending_response;
        let candidate = self.candidate;
        self.deferred[..response_len].copy_from_slice(&pending_response[..response_len]);
        self.deferred[response_len..response_len + candidate_len].copy_from_slice(&candidate[..candidate_len]);
        self.deferred_start = 0;
        self.deferred_len = response_len + candidate_len;
        self.pending_response_len = 0;
        self.pending_position = None;
        self.candidate_len = 0;
    }
}

/// What to write to ask the terminal where its cursor is.
///
/// Both reports are taken inside a synchronized update so the two cursor moves they need never
/// reach the screen.
#[must_use]
pub const fn query_bytes(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Private => "\x1b[?2026h\x1b7\x1b[1G\x1b[?6n\x1b[2G\x1b[?6n\x1b8\x1b[?2026l",
        Protocol::AnsiTagged => "\x1b[?2026h\x1b7\x1b[1G\x1b[6n\x1b[2G\x1b[6n\x1b8\x1b[?2026l",
    }
}

/// The first cursor report anywhere in a block of bytes read back at once.
#[must_use]
pub fn find_position_response(bytes: &[u8]) -> Option<Position> {
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let found = position_response_at(bytes, i);
        if found.is_some() {
            return found;
        }
        i += 1;
    }
    None
}

fn position_response_at(bytes: &[u8], start: usize) -> Option<Position> {
    if bytes[start] != 0x1b {
        return None;
    }
    if start + 2 >= bytes.len() || bytes[start + 1] != b'[' {
        return None;
    }

    let mut row_end = start + 2;
    while row_end < bytes.len() && bytes[row_end].is_ascii_digit() {
        row_end += 1;
    }
    if row_end == start + 2 || row_end >= bytes.len() || bytes[row_end] != b';' {
        return None;
    }

    let mut col_end = row_end + 1;
    while col_end < bytes.len() && bytes[col_end].is_ascii_digit() {
        col_end += 1;
    }
    if col_end == row_end + 1 || col_end >= bytes.len() || bytes[col_end] != b'R' {
        return None;
    }

    let row = parse_digits(&bytes[start + 2..row_end])?;
    let col = parse_digits(&bytes[row_end + 1..col_end])?;
    Position::new(row, col)
}

/// The first cursor report in a block of bytes, or the error the one-shot
/// callers report when there is none.
///
/// # Errors
///
/// Returns [`ResponseParseError::CursorPositionUnavailable`] when no report
/// is there.
pub fn parse_position_response(bytes: &[u8]) -> Result<Position, ResponseParseError> {
    find_position_response(bytes).ok_or(ResponseParseError::CursorPositionUnavailable)
}

fn idle_deadline(now: Duration) -> Duration {
    now.saturating_add(RESPONSE_IDLE_TIMEOUT)
}

fn forward_byte(byte: u8) -> FeedResult {
    let mut forwarded = ForwardBytes::default();
    forwarded.push(byte);
    FeedResult::Forward(forwarded)
}

fn prefix_suffix_start(bytes: &[u8], protocol: Protocol) -> Option<usize> {
    if bytes.len() < 2 {
        return None;
    }
    (1..bytes.len()).find(|&start| classify_candidate(&bytes[start..], protocol) == CandidateStatus::Prefix)
}

fn csi_parameter_start(bytes: &[u8]) -> CsiParameterStart {
    match bytes.first() {
        None => CsiParameterStart::At(0),
        Some(0x1b) => {
            if bytes.len() == 1 {
                CsiParameterStart::Prefix
            } else if bytes[1] == b'[' {
                CsiParameterStart::At(2)
            } else {
                CsiParameterStart::Invalid
            }
        }
        Some(0x9b) => CsiParameterStart::At(1),
        Some(_) => CsiParameterStart::Invalid,
    }
}

/// Whether the bytes so far are a cursor report, could still become one, or
/// never will be.
fn classify_candidate(bytes: &[u8], protocol: Protocol) -> CandidateStatus {
    if bytes.is_empty() {
        return CandidateStatus::Prefix;
    }

    let mut index = match csi_parameter_start(bytes) {
        CsiParameterStart::Prefix => return CandidateStatus::Prefix,
        CsiParameterStart::Invalid => return CandidateStatus::Invalid,
        CsiParameterStart::At(index) => index,
    };

    if index == bytes.len() {
        return CandidateStatus::Prefix;
    }
    if protocol == Protocol::Private {
        if bytes[index] != b'?' {
            return CandidateStatus::Invalid;
        }
        index += 1;
    }

    let row_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    let row_len = index - row_start;
    if row_len > 5 {
        return CandidateStatus::Invalid;
    }
    if index == bytes.len() {
        return CandidateStatus::Prefix;
    }
    if row_len == 0 || bytes[index] != b';' {
        return CandidateStatus::Invalid;
    }
    index += 1;

    let col_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    let col_len = index - col_start;
    if col_len > 5 {
        return CandidateStatus::Invalid;
    }
    if index == bytes.len() {
        return CandidateStatus::Prefix;
    }
    if col_len == 0 || bytes[index] != b'R' || index + 1 != bytes.len() {
        return CandidateStatus::Invalid;
    }

    let Some(row) = parse_digits(&bytes[row_start..row_start + row_len]) else {
        return CandidateStatus::Invalid;
    };
    let Some(col) = parse_digits(&bytes[col_start..col_start + col_len]) else {
        return CandidateStatus::Invalid;
    };
    match Position::new(row, col) {
        Some(position) => CandidateStatus::Complete(position),
        None => CandidateStatus::Invalid,
    }
}

fn parse_digits(bytes: &[u8]) -> Option<u16> {
    core::str::from_utf8(bytes).ok()?.parse().ok()
}

#[cfg(test)]
#[path = "cursor_probe_tests.rs"]
mod tests;
