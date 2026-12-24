//! Reading a session back out of its log, up to a boundary somebody named.

use std::num::NonZeroU64;

use trogonai_harness_host::CancelToken;

use crate::durable_state::DurableSessionState;
use crate::event_log::{self, EVENT_FRAME_MAX_BYTES, EventIdentifier, EventLogError, Kind, ReductionStart};
use crate::projection::EventBoundary;
use crate::resume_view::Boundary as ResumeViewBoundary;

/// Why a log could not be replayed up to the position it was handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReplayError {
    /// The log does not say what the position says it says.
    #[error("the event log does not hold the session the position describes")]
    InvalidSessionFormat,
    /// A frame was written by a runtime that writes logs this one does not read.
    #[error("the event log was written under a schema this trogonai does not read")]
    UnsupportedSessionSchema,
    /// The bytes end in the middle of a frame.
    #[error("the event log ends in the middle of a frame")]
    TruncatedEventFrame,
    /// A frame holds more bytes than one frame may.
    #[error("the event log holds a frame larger than one frame may be")]
    EventFrameTooLarge,
    /// The caller stopped before the read finished.
    #[error("the event log read was called off")]
    Cancelled,
}

impl ReplayError {
    /// The word a trace line uses for this refusal.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::InvalidSessionFormat => "InvalidSessionFormat",
            Self::UnsupportedSessionSchema => "UnsupportedSessionSchema",
            Self::TruncatedEventFrame => "TruncatedEventFrame",
            Self::EventFrameTooLarge => "EventFrameTooLarge",
            Self::Cancelled => "Cancelled",
        }
    }
}

impl From<EventLogError> for ReplayError {
    fn from(error: EventLogError) -> Self {
        match error {
            EventLogError::UnsupportedSchema => Self::UnsupportedSessionSchema,
            _ => Self::InvalidSessionFormat,
        }
    }
}

/// Whether a position still describes the log it was written against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryValidation {
    /// The log replays up to it.
    Valid,
    /// It does not, so nothing may be recovered from it.
    Invalid,
}

/// A boundary in a log a writer committed to and can be held to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitPosition {
    /// The run of the log the boundary belongs to.
    pub log_generation: EventIdentifier,
    /// The number of the last frame before it.
    pub through_seq: NonZeroU64,
    /// What that frame was called.
    pub through_event_id: EventIdentifier,
    /// How many bytes of the log end at it.
    pub through_event_log_bytes: NonZeroU64,
}

impl CommitPosition {
    /// The same boundary, as the projection names one.
    #[must_use]
    pub fn boundary(&self) -> EventBoundary {
        EventBoundary {
            log_generation: self.log_generation,
            seq: self.through_seq,
            event_id: self.through_event_id,
            event_log_bytes: self.through_event_log_bytes.get(),
            semantic: true,
        }
    }

    /// The same boundary, as a cached screen names one.
    ///
    /// A screen is painted for a log that stands somewhere, and this is that
    /// somewhere in the terms the cache is written under: the run of the log,
    /// the last event shown, and how long the log was when it was shown.
    #[must_use]
    pub const fn resume_view_boundary(&self) -> ResumeViewBoundary {
        ResumeViewBoundary {
            log_generation: self.log_generation,
            seq: self.through_seq.get(),
            event_log_bytes: self.through_event_log_bytes.get(),
        }
    }
}

/// One frame read out of a log, and where the next one starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line<'source> {
    /// The frame, ending in the newline that closes it.
    pub bytes: &'source str,
    /// The offset the frame after it starts at.
    pub next_offset: u64,
}

/// Reads the frame that starts at `offset`, stopping at `max_end`.
///
/// Answers `None` when the offset is already at or past where the reading was
/// told to stop, or past the end of the log.
///
/// # Errors
///
/// Returns [`ReplayError::TruncatedEventFrame`] when the bytes run out before
/// the frame is closed, and [`ReplayError::EventFrameTooLarge`] when the frame
/// holds more bytes than one frame may.
pub fn read_line_at(source: &str, offset: u64, max_end: u64) -> Result<Option<Line<'_>>, ReplayError> {
    read_line_at_cancellable(source, offset, max_end, &CancelToken::new())
}

/// Reads the frame that starts at `offset`, stopping when the caller cancels.
///
/// # Errors
///
/// Returns [`ReplayError::Cancelled`] when the token is already set.
pub fn read_line_at_cancellable<'source>(
    source: &'source str,
    offset: u64,
    max_end: u64,
    cancel: &CancelToken,
) -> Result<Option<Line<'source>>, ReplayError> {
    if cancel.is_cancelled() {
        return Err(ReplayError::Cancelled);
    }
    read_line_at_inner(source, offset, max_end)
}

fn read_line_at_inner(source: &str, offset: u64, max_end: u64) -> Result<Option<Line<'_>>, ReplayError> {
    let length = source.len() as u64;
    if offset >= max_end || offset >= length {
        return Ok(None);
    }
    let end = usize::try_from(max_end.min(length)).map_err(|_| ReplayError::TruncatedEventFrame)?;
    let start = usize::try_from(offset).map_err(|_| ReplayError::TruncatedEventFrame)?;
    let region = source.get(start..end).ok_or(ReplayError::TruncatedEventFrame)?;
    let Some(newline) = region.find('\n') else {
        return Err(if region.len() > EVENT_FRAME_MAX_BYTES {
            ReplayError::EventFrameTooLarge
        } else {
            ReplayError::TruncatedEventFrame
        });
    };
    let bytes = &region[..=newline];
    if bytes.len() > EVENT_FRAME_MAX_BYTES {
        return Err(ReplayError::EventFrameTooLarge);
    }
    Ok(Some(Line {
        bytes,
        next_offset: offset + bytes.len() as u64,
    }))
}

/// The run of the log the first frame belongs to.
///
/// # Errors
///
/// Returns [`ReplayError`] when the log does not open with the frame that
/// starts a session.
pub fn read_first_generation(source: &str) -> Result<EventIdentifier, ReplayError> {
    let first = read_line_at(source, 0, source.len() as u64)?.ok_or(ReplayError::InvalidSessionFormat)?;
    let envelope = event_log::decode_frame(first.bytes)?;
    if envelope.seq != NonZeroU64::MIN || envelope.kind() != Kind::SessionStarted {
        return Err(ReplayError::InvalidSessionFormat);
    }
    Ok(envelope.log_generation)
}

/// Whether the log opens with a session that is a subagent child.
///
/// # Errors
///
/// Returns [`ReplayError`] when the log does not open with the frame that
/// starts a session.
pub fn read_subagent_child_identity(source: &str) -> Result<bool, ReplayError> {
    let envelope = read_session_started(source)?;
    match envelope.event {
        event_log::Event::SessionStarted(payload) => Ok(payload.subagent_child),
        _ => Err(ReplayError::InvalidSessionFormat),
    }
}

fn read_session_started(source: &str) -> Result<event_log::Envelope, ReplayError> {
    let first = read_line_at(source, 0, source.len() as u64)?.ok_or(ReplayError::InvalidSessionFormat)?;
    let envelope = event_log::decode_frame(first.bytes)?;
    if envelope.seq != NonZeroU64::MIN || envelope.kind() != Kind::SessionStarted {
        return Err(ReplayError::InvalidSessionFormat);
    }
    Ok(envelope)
}

/// Checks that the log replays up to `position`, and says where that leaves it.
///
/// # Errors
///
/// Returns [`ReplayError`] when it does not.
pub fn scan_commit_position(source: &str, position: CommitPosition) -> Result<EventBoundary, ReplayError> {
    replay_boundary(source, position)?;
    Ok(position.boundary())
}

/// Whether a position written down for recovery still describes the log.
///
/// # Errors
///
/// Returns [`ReplayError::UnsupportedSessionSchema`] when the log was written
/// by a runtime this one does not read; anything else the log might say makes the
/// position [`RecoveryValidation::Invalid`] rather than an error, because a
/// position that cannot be replayed is exactly what this was asked about.
pub fn validate_commit_position_for_recovery(
    source: &str,
    position: CommitPosition,
) -> Result<RecoveryValidation, ReplayError> {
    match replay_range(source, None, position) {
        Ok(_) => Ok(RecoveryValidation::Valid),
        Err(ReplayError::UnsupportedSessionSchema) => Err(ReplayError::UnsupportedSessionSchema),
        Err(_) => Ok(RecoveryValidation::Invalid),
    }
}

/// The session the log holds as of `position`.
///
/// # Errors
///
/// Returns [`ReplayError`] when the log does not end that boundary where the
/// position says it does.
pub fn replay_boundary(source: &str, position: CommitPosition) -> Result<DurableSessionState, ReplayError> {
    replay_range(source, None, position)
}

/// The session a whole log holds, held to the boundary it was copied at.
///
/// A session replayed to a boundary, and the boundary it was replayed to.
#[derive(Debug, Clone, PartialEq)]
pub struct ExactReplay {
    /// The session as of the boundary.
    pub state: DurableSessionState,
    /// Where the log ended.
    pub position: CommitPosition,
}

/// The session a whole log holds, with the boundary it ended on.
///
/// # Errors
///
/// Returns [`ReplayError`] when the log is not exactly that many bytes, or
/// does not end on that frame.
pub fn replay_exact_position(
    source: &str,
    expected_generation: EventIdentifier,
    expected_seq: NonZeroU64,
    expected_bytes: NonZeroU64,
) -> Result<ExactReplay, ReplayError> {
    replay_position(source, expected_generation, expected_seq, expected_bytes, true)
}

/// Replays an explicitly committed prefix while ignoring later bytes.
///
/// Used only by the read-only legacy importer; current sessions never need a
/// watermark or a generation boundary.
///
/// # Errors
///
/// Returns [`ReplayError`] when the prefix does not end on the named frame.
pub fn replay_committed_prefix(
    source: &str,
    expected_generation: EventIdentifier,
    expected_seq: NonZeroU64,
    expected_bytes: NonZeroU64,
) -> Result<ExactReplay, ReplayError> {
    replay_position(source, expected_generation, expected_seq, expected_bytes, false)
}

fn replay_position(
    source: &str,
    expected_generation: EventIdentifier,
    expected_seq: NonZeroU64,
    expected_bytes: NonZeroU64,
    require_exact_length: bool,
) -> Result<ExactReplay, ReplayError> {
    let file_bytes = source.len() as u64;
    if expected_bytes.get() == 0
        || file_bytes < expected_bytes.get()
        || (require_exact_length && file_bytes != expected_bytes.get())
    {
        return Err(ReplayError::InvalidSessionFormat);
    }
    let region = &source[..expected_bytes.get() as usize];
    let reduction = event_log::reduce_jsonl(region, None)?;
    let through = reduction.through.ok_or(ReplayError::InvalidSessionFormat)?;
    if reduction.truncate_from.is_some()
        || reduction.bytes_consumed != expected_bytes.get()
        || through.byte_offset != expected_bytes.get()
        || through.seq != expected_seq
        || through.log_generation != expected_generation
    {
        return Err(ReplayError::InvalidSessionFormat);
    }
    Ok(ExactReplay {
        state: reduction.state,
        position: CommitPosition {
            log_generation: through.log_generation,
            through_seq: through.seq,
            through_event_id: through.event_id,
            through_event_log_bytes: NonZeroU64::new(through.byte_offset).ok_or(ReplayError::InvalidSessionFormat)?,
        },
    })
}

/// The session the log holds as of `position`, carried on from a checkpoint.
///
/// # Errors
///
/// Returns [`ReplayError`] when the checkpoint does not belong to the same run
/// of the log, sits after the position, or the frames between the two do not
/// end that boundary where the position says they do.
pub fn replay_from_checkpoint(
    source: &str,
    checkpoint: CommitPosition,
    state: DurableSessionState,
    position: CommitPosition,
) -> Result<DurableSessionState, ReplayError> {
    replay_range(source, Some((checkpoint, state)), position)
}

fn replay_range(
    source: &str,
    resume: Option<(CommitPosition, DurableSessionState)>,
    position: CommitPosition,
) -> Result<DurableSessionState, ReplayError> {
    let mut start_bytes: u64 = 0;
    let mut start = ReductionStart::default();
    let mut initial = None;
    if let Some((checkpoint, state)) = resume {
        if checkpoint.log_generation != position.log_generation
            || checkpoint.through_seq > position.through_seq
            || checkpoint.through_event_log_bytes > position.through_event_log_bytes
        {
            return Err(ReplayError::InvalidSessionFormat);
        }
        if checkpoint.through_seq == position.through_seq {
            if checkpoint.through_event_log_bytes != position.through_event_log_bytes
                || checkpoint.through_event_id != position.through_event_id
            {
                return Err(ReplayError::InvalidSessionFormat);
            }
            return Ok(state);
        }
        start_bytes = checkpoint.through_event_log_bytes.get();
        start = ReductionStart {
            generation: Some(checkpoint.log_generation),
            next_seq: checkpoint
                .through_seq
                .checked_add(1)
                .ok_or(ReplayError::InvalidSessionFormat)?,
        };
        initial = Some(state);
    }
    let through_bytes = position.through_event_log_bytes.get();
    if (source.len() as u64) < through_bytes {
        return Err(ReplayError::InvalidSessionFormat);
    }
    let region = usize::try_from(start_bytes)
        .ok()
        .zip(usize::try_from(through_bytes).ok())
        .and_then(|(from, to)| source.get(from..to))
        .ok_or(ReplayError::InvalidSessionFormat)?;

    let reduction = event_log::reduce_jsonl_from(region, initial, start)?;
    if reduction.truncate_from.is_some() || reduction.bytes_consumed != through_bytes - start_bytes {
        return Err(ReplayError::InvalidSessionFormat);
    }
    let through = match reduction.through {
        Some(boundary) => EventBoundary {
            log_generation: boundary.log_generation,
            seq: boundary.seq,
            event_id: boundary.event_id,
            event_log_bytes: start_bytes + boundary.byte_offset,
            semantic: true,
        },
        None => return Err(ReplayError::InvalidSessionFormat),
    };
    if through != position.boundary() {
        return Err(ReplayError::InvalidSessionFormat);
    }
    Ok(reduction.state)
}

#[cfg(test)]
#[path = "replay_tests.rs"]
mod tests;
