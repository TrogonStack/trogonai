//! Checkpoint-scoped replay windows for conversation logs.

use trogonai_harness_types::history::{CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn};
use trogonai_harness_types::id::WorkId;

use crate::conversation_event::{ConversationCheckpoint, ConversationEvent};
use crate::conversation_history::{ConversationHistoryError, ConversationTurnBuilder};
use crate::log_frames::{FrameUse, LogFrames};
use crate::replay::{ReplayError, read_line_at};

/// Where a writable open should begin replaying conversation history.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConversationReplayWindow {
    /// The byte offset where replay should start.
    pub offset: u64,
    /// Complete turns before the replay window.
    pub prior_turn_count: usize,
    /// Compaction checkpoints seen before the window.
    pub compaction_count: usize,
    /// The last sequence number belonging to a completed turn.
    pub last_complete_seq: u64,
    /// Where the active user turn begins, when one is open.
    pub active_user_offset: Option<u64>,
    /// Where the latest checkpoint frame was written.
    pub checkpoint_offset: Option<u64>,
    /// How far back the latest checkpoint reaches.
    pub coverage: u64,
}

/// Tracks checkpoint boundaries while a conversation log is replayed for open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConversationReplayScan {
    window: ConversationReplayWindow,
    turn_count: usize,
    last_seq: u64,
    active_user_offset: Option<u64>,
}

impl ConversationReplayScan {
    pub(crate) fn reset_after_truncate(&mut self, last_seq: u64, turn_open: bool) {
        self.last_seq = last_seq;
        if !turn_open {
            self.active_user_offset = None;
        }
    }

    /// Records one replayed frame while opening a writable conversation log.
    ///
    /// # Errors
    ///
    /// Returns [`ConversationHistoryError::InvalidFrame`] when the sequence or
    /// turn shape is invalid.
    pub fn observe(
        &mut self,
        offset: u64,
        seq: u64,
        event: &ConversationEvent,
    ) -> Result<(), ConversationHistoryError> {
        let expected_seq = self
            .last_seq
            .checked_add(1)
            .ok_or(ConversationHistoryError::InvalidFrame)?;
        if seq != expected_seq {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        self.last_seq = seq;
        match event {
            ConversationEvent::ComponentPublication
            | ConversationEvent::ReplyUsage(_)
            | ConversationEvent::TaskContract(_)
            | ConversationEvent::TranscriptAdopted(_) => {
                if self.active_user_offset.is_some() {
                    return Err(ConversationHistoryError::InvalidFrame);
                }
                self.window.last_complete_seq = seq;
            }
            ConversationEvent::User(_) => {
                if self.active_user_offset.is_some() {
                    return Err(ConversationHistoryError::InvalidFrame);
                }
                self.active_user_offset = Some(offset);
            }
            ConversationEvent::TurnCompleted(_) | ConversationEvent::Interrupted(_) => {
                if self.active_user_offset.is_none() {
                    return Err(ConversationHistoryError::InvalidFrame);
                }
                self.active_user_offset = None;
                self.turn_count = self
                    .turn_count
                    .checked_add(1)
                    .ok_or(ConversationHistoryError::InvalidFrame)?;
                self.window.last_complete_seq = seq;
            }
            ConversationEvent::ContextCheckpoint(checkpoint) => {
                self.window = ConversationReplayWindow {
                    offset,
                    prior_turn_count: self.turn_count,
                    compaction_count: self
                        .window
                        .compaction_count
                        .checked_add(1)
                        .ok_or(ConversationHistoryError::InvalidFrame)?,
                    last_complete_seq: seq,
                    active_user_offset: self.active_user_offset,
                    checkpoint_offset: Some(offset),
                    coverage: checkpoint.covers_through_seq,
                };
            }
            ConversationEvent::Assistant(_)
            | ConversationEvent::ToolCall(_)
            | ConversationEvent::ToolResult(_)
            | ConversationEvent::ContextState(_)
            | ConversationEvent::ExternalObservation(_)
            | ConversationEvent::ExternalObservations(_)
            | ConversationEvent::Steering(_) => {}
        }
        Ok(())
    }

    /// Finishes the replay window, retaining exchanges between coverage and the
    /// checkpoint when a checkpoint precedes its coverage.
    pub fn finish(&self, text: &str, length: u64) -> Result<ConversationReplayWindow, ConversationHistoryError> {
        self.finish_in(&LogFrames::lazy(text), text, length)
    }

    fn finish_in(
        &self,
        frames: &LogFrames<'_>,
        text: &str,
        length: u64,
    ) -> Result<ConversationReplayWindow, ConversationHistoryError> {
        let mut window = self.window;
        if window.checkpoint_offset.is_some() {
            window.offset = 0;
            window.active_user_offset = None;
            window.prior_turn_count = 0;
            let mut offset = 0u64;
            while offset < length {
                let line = match read_line_at(text, offset, length)? {
                    Some(line) => line,
                    None => break,
                };
                let decoded = frames.envelope(line.bytes)?;
                if decoded.seq > window.coverage {
                    break;
                }
                match decoded.event {
                    ConversationEvent::User(_) => window.active_user_offset = Some(offset),
                    ConversationEvent::TurnCompleted(_) | ConversationEvent::Interrupted(_) => {
                        window.active_user_offset = None;
                        window.prior_turn_count += 1;
                    }
                    ConversationEvent::ComponentPublication
                    | ConversationEvent::ReplyUsage(_)
                    | ConversationEvent::TaskContract(_)
                    | ConversationEvent::TranscriptAdopted(_)
                    | ConversationEvent::Assistant(_)
                    | ConversationEvent::ToolCall(_)
                    | ConversationEvent::ToolResult(_)
                    | ConversationEvent::ContextState(_)
                    | ConversationEvent::ExternalObservation(_)
                    | ConversationEvent::ExternalObservations(_)
                    | ConversationEvent::Steering(_)
                    | ConversationEvent::ContextCheckpoint(_) => {}
                }
                offset = line.next_offset;
            }
            window.offset = offset;
        }
        Ok(window)
    }
}

/// Finds the replay window for a conversation log.
///
/// # Errors
///
/// Returns [`ConversationHistoryError`] when the log cannot be replayed.
pub fn find_conversation_replay_window(
    text: &str,
    length: u64,
) -> Result<ConversationReplayWindow, ConversationHistoryError> {
    find_conversation_replay_window_in(&LogFrames::lazy(text), text, length)
}

fn find_conversation_replay_window_in(
    frames: &LogFrames<'_>,
    text: &str,
    length: u64,
) -> Result<ConversationReplayWindow, ConversationHistoryError> {
    let mut scan = ConversationReplayScan::default();
    let mut offset = 0u64;
    while offset < length {
        let line = match read_line_at(text, offset, length) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(ReplayError::TruncatedEventFrame) => break,
            Err(error) => return Err(error.into()),
        };
        let decoded = frames.envelope(line.bytes)?;
        scan.observe(offset, decoded.seq, &decoded.event)?;
        offset = line.next_offset;
    }
    scan.finish_in(frames, text, length)
}

/// Replays conversation history up to `length`, honoring an optional window.
pub fn replay_conversation_history(
    text: &str,
    length: u64,
    replay_window: Option<ConversationReplayWindow>,
) -> Result<(Vec<HistoryTurn>, u64, Option<WorkId>), ConversationHistoryError> {
    if crate::logical_read::contains_projection(text, length)? {
        return Err(ConversationHistoryError::InvalidFrame);
    }
    let (history, seq, work) = replay_conversation_history_projected(text, length, replay_window)?;
    Ok((history.turns, seq, work))
}

pub(crate) struct ProjectedHistory {
    pub(crate) turns: Vec<HistoryTurn>,
    pub(crate) reads: Vec<crate::logical_read::PendingReadResult>,
}

pub(crate) fn replay_conversation_history_projected(
    text: &str,
    length: u64,
    replay_window: Option<ConversationReplayWindow>,
) -> Result<(ProjectedHistory, u64, Option<WorkId>), ConversationHistoryError> {
    let prefix = text
        .get(..usize::try_from(length).map_err(|_| ConversationHistoryError::InvalidFrame)?)
        .ok_or(ConversationHistoryError::InvalidFrame)?;
    crate::canonical_checkpoint::Scan::text(prefix)?;
    replay_projected_history_scanned(
        &mut LogFrames::lazy(text),
        text,
        length,
        replay_window,
        false,
        FrameUse::Last,
    )
}

/// Replays the first `length` bytes of `text`, the log `frames` decoded,
/// for a caller that has already scanned those bytes' canonical checkpoint
/// frames with [`crate::canonical_checkpoint::Scan::text`] and found them
/// sound. `allow_pending_projection` keeps projected results still waiting to be read.
/// `frame_use` says whether another reader still needs the frames.
pub(crate) fn replay_projected_history_scanned(
    frames: &mut LogFrames<'_>,
    text: &str,
    length: u64,
    replay_window: Option<ConversationReplayWindow>,
    allow_pending_projection: bool,
    frame_use: FrameUse,
) -> Result<(ProjectedHistory, u64, Option<WorkId>), ConversationHistoryError> {
    let window = match replay_window {
        Some(window) => window,
        None => find_conversation_replay_window_in(frames, text, length)?,
    };
    let conversation_seq = window.last_complete_seq;
    let mut offset = window.offset;
    let mut history = Vec::new();
    let mut reads = Vec::new();
    let mut builder = ConversationTurnBuilder::default();
    if let Some(checkpoint_offset) = window.checkpoint_offset {
        let line = read_line_at(text, checkpoint_offset, length)?.ok_or(ConversationHistoryError::InvalidFrame)?;
        let decoded = frames.envelope(line.bytes)?;
        let ConversationEvent::ContextCheckpoint(ConversationCheckpoint { summary, .. }) = &decoded.event else {
            return Err(ConversationHistoryError::InvalidFrame);
        };
        history.push(HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new(
            summary.clone(),
            window.prior_turn_count,
            window.compaction_count,
        )));
    }
    let mut covered = ContextHistoryCut::default();
    if let Some(user_offset) = window.active_user_offset {
        let line = read_line_at(text, user_offset, length)?.ok_or(ConversationHistoryError::InvalidFrame)?;
        let decoded = frames.envelope(line.bytes)?;
        let ConversationEvent::User(value) = &decoded.event else {
            return Err(ConversationHistoryError::InvalidFrame);
        };
        builder.begin(value.clone())?;
        let mut progress = crate::conversation_writer::ConversationProgress::default();
        let mut prior_context = None;
        let mut cursor = line.next_offset;
        while cursor < offset {
            let line = read_line_at(text, cursor, offset)?.ok_or(ConversationHistoryError::InvalidFrame)?;
            let decoded = frames.envelope(line.bytes)?;
            progress
                .observe(decoded.seq, &decoded.event, None)
                .map_err(|_| ConversationHistoryError::InvalidFrame)?;
            if let ConversationEvent::ContextState(context) = &decoded.event
                && prior_context.replace(context.clone()).is_some()
            {
                return Err(ConversationHistoryError::InvalidFrame);
            }
            cursor = line.next_offset;
        }
        covered = progress.current_cut();
        if let Some(mut context) = prior_context {
            crate::context_history::retain_context_suffix(
                &mut context.notes,
                &mut context.initial_runtime_context,
                covered,
            );
            builder.observe(ConversationEvent::ContextState(context))?;
        }
    }
    let mut checkpoint_turn_open = window.active_user_offset.is_some();
    while offset < length {
        let line = match read_line_at(text, offset, length) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(ReplayError::TruncatedEventFrame) => break,
            Err(error) => return Err(error.into()),
        };
        let (decoded, projection) = crate::logical_read::decode_frame(frames, line.bytes, frame_use)?;
        let completed = match decoded.event {
            ConversationEvent::ComponentPublication
            | ConversationEvent::ReplyUsage(_)
            | ConversationEvent::TaskContract(_)
            | ConversationEvent::TranscriptAdopted(_) => None,
            ConversationEvent::ExternalObservation(value) => {
                builder.observe(ConversationEvent::ExternalObservation(value))?
            }
            ConversationEvent::ExternalObservations(value) => {
                builder.observe(ConversationEvent::ExternalObservations(value))?
            }
            ConversationEvent::ContextState(mut value) => {
                crate::context_history::retain_context_suffix(
                    &mut value.notes,
                    &mut value.initial_runtime_context,
                    covered,
                );
                builder.observe(ConversationEvent::ContextState(value))?
            }
            ConversationEvent::User(value) => {
                covered = ContextHistoryCut::default();
                builder.begin(value)?;
                None
            }
            ConversationEvent::Assistant(value) => {
                builder.append_assistant(value)?;
                None
            }
            ConversationEvent::ToolCall(value) => {
                builder.append_tool_call(value)?;
                None
            }
            ConversationEvent::ToolResult(value) => {
                match projection {
                    Some(projection) => builder.append_projected_tool_result(*value, projection)?,
                    None => builder.append_tool_result(*value)?,
                }
                None
            }
            ConversationEvent::Steering(value) => {
                builder.append_steering(value.text)?;
                None
            }
            ConversationEvent::TurnCompleted(value) => {
                checkpoint_turn_open = false;
                builder.finish_assistant(value).map(Some)?
            }
            ConversationEvent::Interrupted(value) => {
                checkpoint_turn_open = false;
                builder.finish_interrupted(value).map(Some)?
            }
            ConversationEvent::ContextCheckpoint(_) => {
                builder.finish_standalone()?;
                checkpoint_turn_open = builder.has_open_user();
                None
            }
        };
        if let Some(turn) = completed {
            reads.extend(builder.take_projected_results(history.len()));
            history.push(turn);
        }
        offset = line.next_offset;
    }
    let open_work_id = if checkpoint_turn_open {
        builder.take_open_work_id()
    } else {
        None
    };
    if builder.has_projected_results() && !allow_pending_projection {
        return Err(ConversationHistoryError::InvalidFrame);
    }
    Ok((
        ProjectedHistory { turns: history, reads },
        conversation_seq,
        open_work_id,
    ))
}

/// Reads every complete turn in a bounded prefix of a conversation log.
pub fn load_conversation_archive_from_text(
    text: &str,
    length: u64,
    close_open_turn: bool,
) -> Result<Vec<HistoryTurn>, ConversationHistoryError> {
    if crate::logical_read::contains_projection(text, length)? {
        return Err(ConversationHistoryError::InvalidFrame);
    }
    load_projected_conversation_archive_from_text(text, length, close_open_turn).map(|history| history.turns)
}

pub(crate) fn load_projected_conversation_archive_from_text(
    text: &str,
    length: u64,
    close_open_turn: bool,
) -> Result<ProjectedHistory, ConversationHistoryError> {
    load_projected_conversation_archive_in(&mut LogFrames::lazy(text), text, length, close_open_turn)
}

/// [`load_projected_conversation_archive_from_text`] over `text`, the log
/// `frames` decoded. It moves the frames out, so a later reader would decode them again.
pub(crate) fn load_projected_conversation_archive_in(
    frames: &mut LogFrames<'_>,
    text: &str,
    length: u64,
    close_open_turn: bool,
) -> Result<ProjectedHistory, ConversationHistoryError> {
    let mut offset = 0u64;
    let mut turns = Vec::new();
    let mut reads = Vec::new();
    let mut builder = ConversationTurnBuilder::default();
    let mut raw_turn_count = 0usize;
    let mut compaction_count = 0usize;
    while offset < length {
        let line = match read_line_at(text, offset, length) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(ReplayError::TruncatedEventFrame) => break,
            Err(error) => return Err(error.into()),
        };
        let (decoded, projection) = crate::logical_read::decode_frame(frames, line.bytes, FrameUse::Last)?;
        let completed = match decoded.event {
            ConversationEvent::ComponentPublication
            | ConversationEvent::ReplyUsage(_)
            | ConversationEvent::TaskContract(_)
            | ConversationEvent::TranscriptAdopted(_) => None,
            ConversationEvent::ExternalObservation(value) => {
                builder.observe(ConversationEvent::ExternalObservation(value))?
            }
            ConversationEvent::ExternalObservations(value) => {
                builder.observe(ConversationEvent::ExternalObservations(value))?
            }
            ConversationEvent::ContextState(value) => builder.observe(ConversationEvent::ContextState(value))?,
            ConversationEvent::User(value) => {
                builder.begin(value)?;
                None
            }
            ConversationEvent::Assistant(value) => {
                builder.append_assistant(value)?;
                None
            }
            ConversationEvent::ToolCall(value) => {
                builder.append_tool_call(value)?;
                None
            }
            ConversationEvent::ToolResult(value) => {
                match projection {
                    Some(projection) => builder.append_projected_tool_result(*value, projection)?,
                    None => builder.append_tool_result(*value)?,
                }
                None
            }
            ConversationEvent::Steering(value) => {
                builder.append_steering(value.text)?;
                None
            }
            ConversationEvent::TurnCompleted(value) => builder.finish_assistant(value).map(Some)?,
            ConversationEvent::Interrupted(value) => builder.finish_interrupted(value).map(Some)?,
            ConversationEvent::ContextCheckpoint(checkpoint) => {
                if !builder.tool_batch_empty() {
                    return Err(ConversationHistoryError::InvalidFrame);
                }
                builder.finish_standalone()?;
                compaction_count += 1;
                Some(HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new(
                    checkpoint.summary,
                    raw_turn_count,
                    compaction_count,
                )))
            }
        };
        if let Some(turn) = completed {
            if !matches!(turn, HistoryTurn::CompactedSummary(_)) {
                reads.extend(builder.take_projected_results(turns.len()));
                raw_turn_count += 1;
            }
            turns.push(turn);
        }
        offset = line.next_offset;
    }
    if close_open_turn && builder.has_open_user() {
        let turn = builder.finish_interrupted(crate::conversation_event::ConversationInterruption {
            reason: trogonai_harness_types::history::InterruptedTerminalReason::Failed,
            partial_text: None,
            command_replay_ref: None,
            command_replay_bytes: None,
            command_artifact_ref: None,
            files: Vec::new(),
            turn_summary: None,
            cancellation_origin: trogonai_harness_types::CancellationOrigin::Turn,
            definition: None,
        })?;
        reads.extend(builder.take_projected_results(turns.len()));
        turns.push(turn);
    }
    if builder.has_projected_results() {
        return Err(ConversationHistoryError::InvalidFrame);
    }
    Ok(ProjectedHistory { turns, reads })
}
