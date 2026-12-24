//! Recovering a conversation log from a validated prefix.

use crate::constants::CONVERSATION_RECOVERY_COPY_CHUNK_BYTES as COPY_CHUNK_BYTES;
use trogonai_harness_host::private_state::PrivateStore;

use crate::authority::{event_file_stat, open_session_file};
use crate::conversation_event::{
    ConversationEvent, ConversationInterruption, encode_conversation_frame, validate_envelope_transition,
};
use crate::conversation_history::{ConversationHistoryError, ConversationTurnBuilder};
use crate::conversation_transition::{ConversationStateView, PendingToolCall};
use crate::conversation_writer::ConversationProgress;
use crate::log::{SessionOpenError, open_managed_file};
use crate::log_frames::LogFrames;
use crate::log_markers::{EVENTS_FILE, OpenMode};
use crate::replay::{ReplayError, read_line_at};

/// Where a damaged conversation log may be cut back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConversationRecoveryBoundary {
    /// Bytes retained from the start of the log.
    pub bytes: u64,
    /// The last valid sequence number in the retained prefix.
    pub seq: u64,
    /// Timestamp of the boundary frame.
    pub timestamp_ms: i64,
    /// Whether an open turn ends at the boundary.
    pub turn_open: bool,
}

/// What a conversation directory still needs after scanning its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConversationRecovery {
    /// Where the log may be cut.
    pub boundary: ConversationRecoveryBoundary,
}

/// Why a conversation recovery scan refused to answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConversationRecoveryError {
    /// The log is already complete.
    #[error("the conversation log does not need recovery")]
    NotNeeded,
    /// No safe recovery boundary could be found.
    #[error("the conversation log has no safe recovery boundary")]
    BoundaryInvalid,
    /// The log could not be read.
    #[error(transparent)]
    History(#[from] ConversationHistoryError),
    /// The directory could not be opened.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
}

impl From<ReplayError> for ConversationRecoveryError {
    fn from(error: ReplayError) -> Self {
        Self::History(error.into())
    }
}

struct ScanWriterState {
    last_seq: u64,
    latest_checkpoint_coverage: u64,
    turn_open: bool,
    pending_tool_calls: Vec<PendingToolCall>,
}

impl ScanWriterState {
    fn state_view(&self) -> ConversationStateView {
        ConversationStateView {
            last_seq: self.last_seq,
            latest_checkpoint_coverage: self.latest_checkpoint_coverage,
            pending_tool_calls: self.pending_tool_calls.clone(),
        }
    }

    fn apply_replayed_event(&mut self, seq: u64, event: &ConversationEvent) -> Result<(), ConversationHistoryError> {
        self.turn_open = crate::conversation_writer::next_conversation_turn_open(self.turn_open, event)
            .map_err(|_| ConversationHistoryError::InvalidFrame)?;
        match event {
            ConversationEvent::ToolCall(call) => {
                self.pending_tool_calls.push(PendingToolCall {
                    call_id: call.call_id.clone(),
                    tool_name: call.tool_name.clone(),
                    seq,
                });
            }
            ConversationEvent::ToolResult(result) => {
                let index = self
                    .pending_tool_calls
                    .iter()
                    .position(|pending| pending.call_id == result.call_id)
                    .ok_or(ConversationHistoryError::InvalidFrame)?;
                self.pending_tool_calls.remove(index);
            }
            ConversationEvent::ContextCheckpoint(checkpoint) => {
                self.latest_checkpoint_coverage = checkpoint.covers_through_seq;
            }
            ConversationEvent::Interrupted(_) => self.pending_tool_calls.clear(),
            ConversationEvent::ComponentPublication
            | ConversationEvent::ReplyUsage(_)
            | ConversationEvent::TaskContract(_)
            | ConversationEvent::TranscriptAdopted(_)
            | ConversationEvent::User(_)
            | ConversationEvent::Assistant(_)
            | ConversationEvent::ContextState(_)
            | ConversationEvent::ExternalObservation(_)
            | ConversationEvent::ExternalObservations(_)
            | ConversationEvent::Steering(_)
            | ConversationEvent::TurnCompleted(_) => {}
        }
        self.last_seq = seq;
        Ok(())
    }
}

pub(crate) struct ScanResult {
    /// Where the log would be cut back to.
    pub(crate) boundary: ConversationRecoveryBoundary,
    /// Whether the log already ends on a closed boundary.
    pub(crate) complete: bool,
    /// The sequence number of the last frame, when the log is whole and ends on
    /// a context checkpoint inside a turn that is still open.
    ///
    /// That is the only open turn the writer keeps: it cuts a turn back to its
    /// last context checkpoint, so a turn open past one is cut back, and
    /// whatever else is there is the resume point.
    ///
    /// A writable open settles it only when [`OpenTurnFate`] says so.
    pub(crate) open_turn_at_end: Option<u64>,
}

/// What a writable open does with a turn the log leaves open.
///
/// The recovery checkpoint decides. It is the one place both the open and
/// `doctor` read, so a sweep and the report that asked for it cannot
/// disagree about which open turns are settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenTurnFate {
    /// Nothing stands for the turn: the open appends an interruption to close it.
    Close,
    /// A prepared compaction's source: the open writes it into history.
    Restore,
    /// Any other checkpoint is the turn's resume point: the open leaves the turn as it is.
    Leave,
}

impl OpenTurnFate {
    pub(crate) fn of(checkpoint: Option<&crate::durable_state::RecoveryCheckpoint>) -> Self {
        match checkpoint {
            None => Self::Close,
            Some(checkpoint) if checkpoint.cause == trogonai_harness_types::ModelRecoveryCause::CompactionPrepared => {
                Self::Restore
            }
            Some(_) => Self::Leave,
        }
    }

    /// Whether the open changes the log or its sidecars for this turn.
    pub(crate) fn settles(self) -> bool {
        self != Self::Leave
    }
}

async fn read_events_text(store: &PrivateStore) -> Result<(String, u64), ConversationRecoveryError> {
    if crate::conversation_storage::read_conversation_metadata(store)
        .await
        .map_err(|_| ConversationRecoveryError::BoundaryInvalid)?
        .is_some_and(|metadata| metadata.needs_logical_reader())
    {
        return Err(ConversationRecoveryError::BoundaryInvalid);
    }
    let dir = store.handle().as_ref();
    let stat = event_file_stat(dir, EVENTS_FILE)
        .await
        .map_err(|_| ConversationRecoveryError::Open(SessionOpenError::NotFound))?;
    let file = open_session_file(dir, EVENTS_FILE, OpenMode::ReadOnly)
        .await
        .map_err(|_| ConversationRecoveryError::Open(SessionOpenError::NotFound))?
        .ok_or(ConversationRecoveryError::Open(SessionOpenError::NotFound))?;
    let bytes = file
        .read_all(usize::try_from(stat.size).unwrap_or(usize::MAX))
        .await
        .map_err(|failure| ConversationRecoveryError::Open(SessionOpenError::Host(failure)))?;
    let text = String::from_utf8(bytes).map_err(|_| ConversationRecoveryError::BoundaryInvalid)?;
    Ok((text, stat.size))
}

pub(crate) fn scan_conversation_recovery(text: &str, length: u64) -> Result<ScanResult, ConversationRecoveryError> {
    scan_conversation_recovery_in(&LogFrames::lazy(text), text, length)
}

/// [`scan_conversation_recovery`] over `text`, the log `frames` decoded.
pub(crate) fn scan_conversation_recovery_in(
    frames: &LogFrames<'_>,
    text: &str,
    length: u64,
) -> Result<ScanResult, ConversationRecoveryError> {
    if crate::logical_read::contains_projection_in(frames, text, length)
        .map_err(|_| ConversationRecoveryError::BoundaryInvalid)?
    {
        return Err(ConversationRecoveryError::BoundaryInvalid);
    }
    // Each frame must also replay into history. Only the projection check
    // past `length` and the turn builder can refuse one: the canonical scan
    // and envelope decode above already passed on the same lines.
    let text_length = u64::try_from(text.len()).unwrap_or(u64::MAX);
    let projected_past_length =
        length != text_length && crate::logical_read::contains_projection_in(frames, text, text_length).unwrap_or(true);
    let mut history = ConversationTurnBuilder::default();
    let mut state = ScanWriterState {
        last_seq: 0,
        latest_checkpoint_coverage: 0,
        turn_open: false,
        pending_tool_calls: Vec::new(),
    };
    let mut boundary = ConversationRecoveryBoundary {
        bytes: 0,
        seq: 0,
        timestamp_ms: 0,
        turn_open: false,
    };
    let mut canonical = crate::canonical_checkpoint::Scan::default();
    let mut offset = 0u64;
    let mut coverage_seq = 0u64;
    let mut ended_on_checkpoint = false;
    let mut coverage_progress = ConversationProgress::default();
    'scan: while offset < length {
        let line = match read_line_at(text, offset, length) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(ReplayError::TruncatedEventFrame) | Err(ReplayError::EventFrameTooLarge) => break,
            Err(error) => return Err(error.into()),
        };
        let decoded = match frames.envelope(line.bytes) {
            Ok(decoded) => decoded,
            Err(_) => break 'scan,
        };
        if canonical.observe_in(frames, line.bytes).is_err() {
            break 'scan;
        }
        if validate_envelope_transition(&state.state_view(), &decoded).is_err() {
            break 'scan;
        }
        if let ConversationEvent::ContextCheckpoint(checkpoint) = &decoded.event {
            let coverage = checkpoint.covers_through_seq;
            let mut coverage_offset = 0u64;
            while coverage_seq < coverage {
                let covered = read_line_at(text, coverage_offset, offset)
                    .map_err(|_| ConversationRecoveryError::BoundaryInvalid)?
                    .ok_or(ConversationRecoveryError::BoundaryInvalid)?;
                let frame = frames
                    .envelope(covered.bytes)
                    .map_err(|_| ConversationRecoveryError::BoundaryInvalid)?;
                coverage_progress
                    .observe(frame.seq, &frame.event, None)
                    .map_err(|_| ConversationRecoveryError::BoundaryInvalid)?;
                coverage_seq = frame.seq;
                coverage_offset = covered.next_offset;
            }
            if coverage_progress.pending != 0 {
                break 'scan;
            }
        }
        if state.apply_replayed_event(decoded.seq, &decoded.event).is_err() {
            break 'scan;
        }
        if projected_past_length
            || crate::logical_read::is_projection_schema(decoded.schema_version)
            || history.observe(decoded.event.clone()).is_err()
            || (line.next_offset == text_length && !canonical.at_boundary())
        {
            break 'scan;
        }
        offset = line.next_offset;
        ended_on_checkpoint = matches!(decoded.event, ConversationEvent::ContextCheckpoint(_));
        if canonical.at_boundary()
            && (!state.turn_open
                || matches!(
                    decoded.event,
                    ConversationEvent::ContextCheckpoint(_) if state.pending_tool_calls.is_empty()
                ))
        {
            boundary = ConversationRecoveryBoundary {
                bytes: offset,
                seq: state.last_seq,
                timestamp_ms: decoded.timestamp_ms,
                turn_open: state.turn_open,
            };
        }
    }
    let complete = offset == length && boundary.bytes == length;
    if !complete && boundary.bytes == 0 {
        return Err(ConversationRecoveryError::BoundaryInvalid);
    }
    Ok(ScanResult {
        boundary,
        complete,
        open_turn_at_end: (offset == length && state.turn_open && ended_on_checkpoint).then_some(state.last_seq),
    })
}

/// Finds the recovery boundary for a conversation directory.
pub async fn find_conversation_recovery_boundary(
    store: &PrivateStore,
) -> Result<ConversationRecoveryBoundary, ConversationRecoveryError> {
    let (text, length) = read_events_text(store).await?;
    let scan = scan_conversation_recovery(&text, length)?;
    if scan.complete {
        return Err(ConversationRecoveryError::NotNeeded);
    }
    Ok(scan.boundary)
}

/// Classifies whether a conversation directory needs recovery.
pub async fn classify_conversation_recovery(
    store: &PrivateStore,
) -> Result<ConversationRecovery, ConversationRecoveryError> {
    let (text, length) = read_events_text(store).await?;
    let scan = scan_conversation_recovery(&text, length)?;
    if scan.complete {
        return Err(ConversationRecoveryError::NotNeeded);
    }
    Ok(ConversationRecovery {
        boundary: scan.boundary,
    })
}

/// Copies a validated conversation prefix into an unpublished target directory.
pub async fn copy_conversation_recovery_prefix(
    source: &PrivateStore,
    target: &PrivateStore,
    boundary: ConversationRecoveryBoundary,
) -> Result<(), ConversationRecoveryError> {
    let source_dir = source.handle().as_ref();
    let target_dir = target.handle().as_ref();
    let input = open_session_file(source_dir, EVENTS_FILE, OpenMode::ReadOnly)
        .await
        .map_err(|_| ConversationRecoveryError::Open(SessionOpenError::NotFound))?
        .ok_or(ConversationRecoveryError::Open(SessionOpenError::NotFound))?;
    let mut output = open_managed_file(target_dir, EVENTS_FILE, OpenMode::Writable)
        .await
        .map_err(ConversationRecoveryError::Open)?;
    let mut offset = 0u64;
    while offset < boundary.bytes {
        let count = usize::try_from((boundary.bytes - offset).min(COPY_CHUNK_BYTES as u64)).unwrap_or(COPY_CHUNK_BYTES);
        let chunk = input
            .read_range(offset, count)
            .await
            .map_err(|failure| ConversationRecoveryError::Open(SessionOpenError::Host(failure)))?;
        if chunk.len() != count {
            return Err(ConversationRecoveryError::BoundaryInvalid);
        }
        output
            .write_at(offset, &chunk)
            .await
            .map_err(|failure| ConversationRecoveryError::Open(SessionOpenError::Host(failure)))?;
        offset += count as u64;
    }
    if boundary.turn_open {
        let interrupted = encode_conversation_frame(&crate::conversation_event::ConversationEnvelope {
            compatibility_usage_totals: None,
            schema_version: crate::conversation_frame::CONVERSATION_SCHEMA_VERSION,
            seq: boundary
                .seq
                .checked_add(1)
                .ok_or(ConversationRecoveryError::BoundaryInvalid)?,
            timestamp_ms: boundary.timestamp_ms,
            event: ConversationEvent::Interrupted(ConversationInterruption {
                reason: trogonai_harness_types::history::InterruptedTerminalReason::Failed,
                partial_text: None,
                command_replay_ref: None,
                command_replay_bytes: None,
                command_artifact_ref: None,
                files: Vec::new(),
                turn_summary: None,
                cancellation_origin: trogonai_harness_types::CancellationOrigin::Turn,
                definition: None,
            }),
        })
        .map_err(|_| ConversationRecoveryError::BoundaryInvalid)?;
        output
            .write_at(offset, interrupted.as_bytes())
            .await
            .map_err(|failure| ConversationRecoveryError::Open(SessionOpenError::Host(failure)))?;
        offset = offset
            .checked_add(u64::try_from(interrupted.len()).unwrap_or(u64::MAX))
            .ok_or(ConversationRecoveryError::BoundaryInvalid)?;
    }
    output
        .set_length(offset)
        .await
        .map_err(|failure| ConversationRecoveryError::Open(SessionOpenError::Host(failure)))?;
    output
        .sync()
        .await
        .map_err(|failure| ConversationRecoveryError::Open(SessionOpenError::Host(failure)))?;
    Ok(())
}

#[cfg(test)]
#[path = "conversation_recovery_tests.rs"]
mod tests;
