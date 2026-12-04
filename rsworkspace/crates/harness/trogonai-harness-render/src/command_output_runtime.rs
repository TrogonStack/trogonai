//! Retained command-output state and paint-time projections.

use std::collections::HashMap;
use std::mem::size_of;

use thiserror::Error;
use trogonai_harness_text::width::{prefix_by_width_ignoring_ansi, visible_width_ignoring_ansi};
use trogonai_harness_tooling::command_output::{CanonicalOutput, Decoder, DecoderSink, Stream};
use trogonai_harness_types::notice::SemanticNotice;
use trogonai_harness_types::{CommandProcessOutcome, ToolLifecycleId};

use crate::assistant_wrap::{wrap_literal_command_output, wrap_literal_command_output_prefix};
use crate::transcript_blocks::{CommandOutputDisplayState, RawEntryClass, Styles, ToolDetailRecord, TranscriptEntry};
use crate::transcript_entry_log::EntryLog;

mod constants;
pub use constants::COMPACT_OUTPUT_ROW_LIMIT;

/// One retained logical command-output record.
#[derive(Clone, Debug)]
pub struct CommandOutputLine {
    /// Source stream.
    pub stream: Stream,
    /// Presentation-safe bytes.
    pub text: Vec<u8>,
    /// Position in the complete logical output.
    pub record_ordinal: usize,
    /// Transcript entry identity.
    pub entry_id: Option<u32>,
    /// Whether a newline terminated this record.
    pub terminated: bool,
    /// Whether this record emitted visible content.
    pub visible: bool,
}

impl Default for CommandOutputLine {
    fn default() -> Self {
        Self {
            stream: Stream::Stdout,
            text: Vec::new(),
            record_ordinal: 0,
            entry_id: None,
            terminated: false,
            visible: true,
        }
    }
}

/// A removed interval represented by one empty transcript anchor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandOutputPrunedRange {
    /// Entry retaining the range's transcript position.
    pub anchor_entry_id: u32,
    /// Inclusive first record.
    pub start_record: usize,
    /// Exclusive last record.
    pub end_record: usize,
}

/// One timestamped full-detail record shown only in the ctrl+o transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FullDetailRecord {
    /// The notice this record carries.
    pub notice: SemanticNotice,
    /// When the record was created.
    pub created_at_ms: i64,
}

/// Structured output retained for one command.
#[derive(Clone, Debug, Default)]
pub struct CommandOutputBlock {
    /// Stable entry representing the sealed block.
    pub entry_id: Option<u32>,
    /// Tool lifecycle that owns this block.
    pub lifecycle_id: Option<ToolLifecycleId>,
    /// Logical records observed, retained or not.
    pub total_lines: usize,
    /// Bytes held by retained line text.
    pub retained_text_bytes: usize,
    /// Retained records.
    pub lines: Vec<CommandOutputLine>,
    decoders: [Decoder; 2],
    open_line_indices: [Option<usize>; 2],
    overflow_open_records: [bool; 2],
    overflow_record_visible: [bool; 2],
    /// Whether the structured retention cap was reached.
    pub retention_overflow: bool,
    /// First retained record with an incomplete prefix.
    pub overflow_line_index: Option<usize>,
    /// Removed record intervals.
    pub pruned_ranges: Vec<CommandOutputPrunedRange>,
    /// Entry identities belonging to the active block.
    pub live_entry_ids: Vec<u32>,
    /// Entry identities retained after sealing.
    pub source_entry_ids: Vec<u32>,
}

impl CommandOutputBlock {
    /// Whether transcript entries can be rebuilt from retained records.
    #[must_use]
    pub fn can_reconstruct_entries(&self) -> bool {
        self.pruned_ranges.is_empty()
            && self.lines.len() >= self.live_entry_ids.len()
            && self.lines.len() >= self.source_entry_ids.len()
    }

    /// Whether a retained line is still open for streaming.
    #[must_use]
    pub fn line_is_open(&self, line_index: usize) -> bool {
        self.open_line_indices.contains(&Some(line_index))
    }
}

/// Command output retained behind a folded summary.
#[derive(Clone, Debug, Default)]
pub struct FoldedCommandBlock {
    /// Transcript index of the summary.
    pub summary_transcript_index: usize,
    /// Summary entry identity.
    pub summary_entry_id: Option<u32>,
    /// Folded records.
    pub lines: Vec<CommandOutputLine>,
}

/// Paint policy for command output.
#[derive(Clone, Copy, Debug, Default)]
pub struct CommandOutputRenderPolicy<'a> {
    /// Active terminal styles.
    pub styles: Styles<'a>,
}

/// Byte interval contributed by one transcript entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandOutputEntryProjection {
    /// Transcript entry identity.
    pub entry_id: u32,
    /// Inclusive byte offset.
    pub byte_start: usize,
    /// Exclusive byte offset.
    pub byte_end: usize,
}

/// Compact bytes and their entry ownership.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandOutputProjection {
    /// Rendered bytes.
    pub bytes: Vec<u8>,
    /// Entry intervals in `bytes`.
    pub entries: Vec<CommandOutputEntryProjection>,
}

impl CommandOutputProjection {
    /// Returns bytes owned by `entry_id`.
    #[must_use]
    pub fn bytes_for_entry(&self, entry_id: u32) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|entry| entry.entry_id == entry_id)
            .map(|entry| &self.bytes[entry.byte_start..entry.byte_end])
    }
}

/// Mutable state used by command-output admission, retention, and projection.
#[derive(Debug)]
pub struct CommandOutputRuntime<'a> {
    /// Structured command blocks.
    pub command_output_blocks: Vec<CommandOutputBlock>,
    /// Folded command blocks.
    pub folded_command_blocks: Vec<FoldedCommandBlock>,
    /// Open-block indices.
    pub command_output_display: CommandOutputDisplayState,
    /// Current paint policy.
    pub command_output_render: CommandOutputRenderPolicy<'a>,
    /// Retained transcript entries.
    pub entries: EntryLog,
    /// Tool details used for process outcome lookup.
    pub tool_details: Vec<ToolDetailRecord>,
    /// Full-detail records shown only in the ctrl+o transcript.
    pub full_detail_records: Vec<FullDetailRecord>,
    /// Next transcript identity.
    pub next_entry_id: u32,
    /// Maximum retained structured bytes.
    pub max_retained_transcript_bytes: usize,
    /// Width used while synchronizing entries.
    pub columns: u16,
    /// Injected timestamp for ordinary writes.
    pub created_at_ms: i64,
    /// Earliest dirty entry, or `None` for a whole-transcript repaint.
    pub dirty_entry_id: Option<u32>,
    /// Whether paint was requested.
    pub transcript_dirty: bool,
    /// Advances whenever a retained command-output line is trimmed.
    ///
    /// Trims create pruned ranges and empty blocks that a later retention
    /// pass may coalesce or drop, so retention cannot skip after one.
    pub retention_trim_generation: u64,
}

impl Default for CommandOutputRuntime<'_> {
    fn default() -> Self {
        Self {
            command_output_blocks: Vec::new(),
            folded_command_blocks: Vec::new(),
            command_output_display: CommandOutputDisplayState::default(),
            command_output_render: CommandOutputRenderPolicy::default(),
            entries: EntryLog::new(),
            tool_details: Vec::new(),
            full_detail_records: Vec::new(),
            next_entry_id: 0,
            max_retained_transcript_bytes: usize::MAX,
            columns: 80,
            created_at_ms: 0,
            dirty_entry_id: None,
            transcript_dirty: false,
            retention_trim_generation: 0,
        }
    }
}

/// Failure applying command output to retained state.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum CommandOutputRuntimeError {
    /// Output for a different lifecycle attempted to share an open block.
    #[error("command output lifecycle mismatch")]
    LifecycleMismatch,
    /// A prepared mutation no longer refers to a valid block.
    #[error("prepared command output block is stale")]
    StalePreparedMutation,
}

/// Returns retained bytes held by a folded block.
#[must_use]
pub fn folded_block_retained_bytes(block: &FoldedCommandBlock) -> usize {
    block.lines.iter().map(|line| line.text.len()).sum()
}

/// Returns structured retained bytes held by a command block.
#[must_use]
pub fn command_output_block_retained_bytes(block: &CommandOutputBlock) -> usize {
    let mut total = block.retained_text_bytes;
    for line in &block.lines {
        total = total.saturating_add(size_of::<CommandOutputLine>());
        if line.entry_id.is_some() {
            total = total.saturating_add(size_of::<TranscriptEntry>());
        }
    }
    total = total.saturating_add(
        block
            .pruned_ranges
            .len()
            .saturating_mul(size_of::<CommandOutputPrunedRange>() + size_of::<TranscriptEntry>()),
    );
    total.saturating_add((block.live_entry_ids.len() + block.source_entry_ids.len()).saturating_mul(size_of::<u32>()))
}

/// Returns the admission footprint of one retained line.
#[must_use]
pub const fn command_output_line_retained_bytes(text_bytes: usize) -> usize {
    text_bytes
        .saturating_add(size_of::<CommandOutputLine>())
        .saturating_add(size_of::<TranscriptEntry>())
        .saturating_add(size_of::<u32>())
}

#[derive(Default)]
struct AdmissionSink {
    text_bytes: usize,
    current_record_bytes: usize,
    record_count: usize,
    open: bool,
}

impl AdmissionSink {
    fn begin_record(&mut self) {
        if !self.open {
            self.open = true;
            self.current_record_bytes = 0;
            self.record_count = self.record_count.saturating_add(1);
        }
    }
}

impl DecoderSink for AdmissionSink {
    fn append_text(&mut self, text: &str) {
        self.begin_record();
        self.text_bytes = self.text_bytes.saturating_add(text.len());
        self.current_record_bytes = self.current_record_bytes.saturating_add(text.len());
    }

    fn finish_line(&mut self) {
        self.begin_record();
        self.open = false;
        self.current_record_bytes = 0;
    }

    fn replace_line(&mut self) {
        self.begin_record();
        self.text_bytes = self.text_bytes.saturating_sub(self.current_record_bytes);
        self.current_record_bytes = 0;
    }
}

/// Computes the structured footprint admitted by raw output bytes.
#[must_use]
pub fn command_output_admission_bytes(raw: &[u8]) -> usize {
    let mut decoder = Decoder::default();
    let mut sink = AdmissionSink::default();
    if !raw.is_empty() {
        sink.begin_record();
    }
    decoder.append(raw, &mut sink);
    sink.text_bytes
        .saturating_add(sink.record_count.saturating_mul(command_output_line_retained_bytes(0)))
}

/// Extracts a combined command artifact handle from a finished result envelope.
#[must_use]
pub fn command_artifact_handle_from_result(result: &str) -> Option<&str> {
    let mut truncated = false;
    let mut has_stdout_bytes = false;
    let mut has_stderr_bytes = false;
    for raw_line in result.split('\n') {
        let line = raw_line.trim_end_matches('\r');
        if matches!(line, "<stdout>" | "<stderr>") {
            return None;
        }
        match line {
            "truncated=true" => truncated = true,
            value if value.starts_with("stdout_bytes=") => has_stdout_bytes = true,
            value if value.starts_with("stderr_bytes=") => has_stderr_bytes = true,
            value if value.starts_with("output_file=") => {
                if !(truncated && has_stdout_bytes && has_stderr_bytes) {
                    return None;
                }
                let path = &value["output_file=".len()..];
                let handle = path.rsplit(['/', '\\']).next().unwrap_or(path);
                return (handle.starts_with("trogonai-command-")
                    && handle.ends_with(".log")
                    && !handle.ends_with(".stdout.log")
                    && !handle.ends_with(".stderr.log"))
                .then_some(handle);
            }
            _ => {}
        }
    }
    None
}

/// Removes a folded block and repairs its open index.
pub fn remove_folded_command_block(runtime: &mut CommandOutputRuntime<'_>, index: usize) {
    runtime.folded_command_blocks.remove(index);
    runtime.command_output_display.open_block = repaired_index(runtime.command_output_display.open_block, index);
}

/// Removes a structured command block and repairs its open index.
pub fn remove_command_output_block(runtime: &mut CommandOutputRuntime<'_>, index: usize) {
    runtime.command_output_blocks.remove(index);
    runtime.command_output_display.open_command_block =
        repaired_index(runtime.command_output_display.open_command_block, index);
}

const fn repaired_index(open: Option<usize>, removed: usize) -> Option<usize> {
    match open {
        Some(value) if value == removed => None,
        Some(value) if value > removed => Some(value - 1),
        value => value,
    }
}

/// Clears open display state and drops an unanchored provisional block.
pub fn reset_command_output_display(runtime: &mut CommandOutputRuntime<'_>) {
    if let Some(index) = runtime.command_output_display.open_command_block
        && runtime
            .command_output_blocks
            .get(index)
            .is_some_and(|block| block.entry_id.is_none())
    {
        remove_command_output_block(runtime, index);
    }
    runtime.command_output_display = CommandOutputDisplayState::default();
}

/// Replaces the command-output paint policy.
pub fn set_command_output_render_policy<'a>(runtime: &mut CommandOutputRuntime<'a>, styles: Styles<'a>) {
    runtime.command_output_render = CommandOutputRenderPolicy { styles };
}

#[derive(Debug)]
struct PreparedCanonicalRecord {
    text: Vec<u8>,
}

/// Fully decoded terminated records ready for atomic insertion.
#[derive(Debug)]
pub struct PreparedCanonicalBatch {
    block_index: usize,
    stream: Stream,
    total_record_count: usize,
    retained_bytes_after: usize,
    records: Vec<PreparedCanonicalRecord>,
}

/// One admission decision prepared before mutating transcript state.
#[derive(Debug)]
pub enum PreparedCommandOutputMutation {
    /// Decode incrementally.
    Decode,
    /// Mark an already-overflowing record as visible.
    OverflowFragment {
        /// Target block.
        block_index: usize,
    },
    /// Increase only the logical record count.
    CountOnly {
        /// Target block.
        block_index: usize,
        /// Records represented by the chunk.
        record_count: usize,
    },
    /// Insert fully canonical terminated records in one mutation.
    CanonicalBatch(PreparedCanonicalBatch),
}

/// Prepares the least expensive equivalent mutation for a chunk.
pub fn prepare_command_output_mutation(
    runtime: &CommandOutputRuntime<'_>,
    lifecycle_id: Option<&ToolLifecycleId>,
    stream: Stream,
    text: &[u8],
    record: bool,
) -> Result<PreparedCommandOutputMutation, CommandOutputRuntimeError> {
    let Some(block_index) = runtime.command_output_display.open_command_block else {
        return Ok(PreparedCommandOutputMutation::Decode);
    };
    let block = runtime
        .command_output_blocks
        .get(block_index)
        .ok_or(CommandOutputRuntimeError::StalePreparedMutation)?;
    if !same_lifecycle_id(block.lifecycle_id.as_ref(), lifecycle_id) {
        return Err(CommandOutputRuntimeError::LifecycleMismatch);
    }

    let slot = stream.index();
    if record
        && block.overflow_open_records[slot]
        && block.decoders[slot].is_idle()
        && !text.iter().any(|byte| matches!(byte, b'\r' | b'\n' | 0x1b))
    {
        return Ok(PreparedCommandOutputMutation::OverflowFragment { block_index });
    }
    if record
        && block.retention_overflow
        && block.open_line_indices[slot].is_none()
        && !block.overflow_open_records[slot]
        && text.ends_with(b"\n")
        && is_count_only_command_output(text)
    {
        let record_count = text.iter().filter(|byte| **byte == b'\n').count();
        if record_count > 0 {
            return Ok(PreparedCommandOutputMutation::CountOnly {
                block_index,
                record_count,
            });
        }
    }
    if !record
        || block.total_lines < COMPACT_OUTPUT_ROW_LIMIT + 1
        || block.open_line_indices[slot].is_some()
        || block.overflow_open_records[slot]
    {
        return Ok(PreparedCommandOutputMutation::Decode);
    }

    let mut canonical = CanonicalOutput::default();
    canonical.append(stream, text);
    if canonical.records().is_empty() || canonical.records().iter().any(|record| !record.terminated) {
        return Ok(PreparedCommandOutputMutation::Decode);
    }
    let cap = runtime.max_retained_transcript_bytes;
    let mut retained = retained_command_output_bytes(runtime, block_index);
    let mut records = Vec::new();
    if !block.retention_overflow {
        for record in canonical.records() {
            let footprint = command_output_line_retained_bytes(record.text.len());
            if retained > cap || footprint > cap - retained {
                break;
            }
            retained += footprint;
            records.push(PreparedCanonicalRecord {
                text: record.text.as_bytes().to_vec(),
            });
        }
    }
    Ok(PreparedCommandOutputMutation::CanonicalBatch(PreparedCanonicalBatch {
        block_index,
        stream,
        total_record_count: canonical.records().len(),
        retained_bytes_after: retained,
        records,
    }))
}

fn is_count_only_command_output(text: &[u8]) -> bool {
    text.iter().all(|byte| matches!(byte, b'\n' | b'\t' | 0x20..=0x7e))
}

/// Applies a prepared mutation.
pub fn apply_prepared_command_output_mutation<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    styles: Styles<'a>,
    lifecycle_id: Option<&ToolLifecycleId>,
    stream: Stream,
    text: &[u8],
    record: bool,
    mutation: PreparedCommandOutputMutation,
) -> Result<Option<u32>, CommandOutputRuntimeError> {
    let created_at_ms = runtime.created_at_ms;
    apply_prepared_command_output_mutation_at(
        runtime,
        mutation,
        ApplyMutationContext {
            styles,
            lifecycle_id,
            stream,
            text,
            record,
            created_at_ms,
        },
    )
}

struct ApplyMutationContext<'input, 'styles> {
    styles: Styles<'styles>,
    lifecycle_id: Option<&'input ToolLifecycleId>,
    stream: Stream,
    text: &'input [u8],
    record: bool,
    created_at_ms: i64,
}

fn apply_prepared_command_output_mutation_at<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    mutation: PreparedCommandOutputMutation,
    context: ApplyMutationContext<'_, 'a>,
) -> Result<Option<u32>, CommandOutputRuntimeError> {
    match mutation {
        PreparedCommandOutputMutation::Decode => apply_decoded_command_output_mutation(
            runtime,
            context.styles,
            context.lifecycle_id,
            context.stream,
            context.text,
            context.record,
            context.created_at_ms,
        ),
        PreparedCommandOutputMutation::OverflowFragment { block_index } => {
            let block = runtime
                .command_output_blocks
                .get_mut(block_index)
                .ok_or(CommandOutputRuntimeError::StalePreparedMutation)?;
            block.overflow_record_visible[context.stream.index()] = true;
            let dirty = command_block_dirty_entry_id(block);
            request_transcript_paint(runtime, dirty);
            Ok(None)
        }
        PreparedCommandOutputMutation::CountOnly {
            block_index,
            record_count,
        } => {
            let block = runtime
                .command_output_blocks
                .get_mut(block_index)
                .ok_or(CommandOutputRuntimeError::StalePreparedMutation)?;
            block.total_lines = block.total_lines.saturating_add(record_count);
            let dirty = command_block_dirty_entry_id(block);
            request_transcript_paint(runtime, dirty);
            Ok(None)
        }
        PreparedCommandOutputMutation::CanonicalBatch(batch) => {
            apply_canonical_command_output_batch(runtime, context.styles, batch, context.created_at_ms)
        }
    }
}

fn apply_decoded_command_output_mutation<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    styles: Styles<'a>,
    lifecycle_id: Option<&ToolLifecycleId>,
    stream: Stream,
    text: &[u8],
    record: bool,
    created_at_ms: i64,
) -> Result<Option<u32>, CommandOutputRuntimeError> {
    set_command_output_render_policy(runtime, styles);
    let block_index = ensure_open_command_output_block(runtime, lifecycle_id)?;
    let slot = stream.index();
    let mut decoder = std::mem::take(&mut runtime.command_output_blocks[block_index].decoders[slot]);
    let mut sink = CommandOutputRecordSink {
        runtime,
        block_index,
        stream,
        record,
        created_at_ms,
        first_entry_id: None,
    };
    sink.begin_record();
    decoder.append(text, &mut sink);
    let first = sink.first_entry_id;
    let dirty = first.or_else(|| command_block_dirty_entry_id(&sink.runtime.command_output_blocks[block_index]));
    sink.runtime.command_output_blocks[block_index].decoders[slot] = decoder;
    request_transcript_paint(sink.runtime, dirty);
    Ok(first)
}

fn apply_canonical_command_output_batch<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    styles: Styles<'a>,
    batch: PreparedCanonicalBatch,
    created_at_ms: i64,
) -> Result<Option<u32>, CommandOutputRuntimeError> {
    if batch.block_index >= runtime.command_output_blocks.len() {
        return Err(CommandOutputRuntimeError::StalePreparedMutation);
    }
    set_command_output_render_policy(runtime, styles);
    let first_record_ordinal = runtime.command_output_blocks[batch.block_index].total_lines;
    let retained_count = batch.records.len();
    let mut first_entry_id = None;
    for (record_index, prepared) in batch.records.into_iter().enumerate() {
        let entry_id = append_raw_entry(runtime, created_at_ms);
        let block = &mut runtime.command_output_blocks[batch.block_index];
        block.retained_text_bytes = block.retained_text_bytes.saturating_add(prepared.text.len());
        block.lines.push(CommandOutputLine {
            stream: batch.stream,
            text: prepared.text,
            record_ordinal: first_record_ordinal.saturating_add(record_index),
            entry_id: Some(entry_id),
            terminated: true,
            visible: true,
        });
        block.live_entry_ids.push(entry_id);
        first_entry_id.get_or_insert(entry_id);
    }
    let block = &mut runtime.command_output_blocks[batch.block_index];
    block.total_lines = block.total_lines.saturating_add(batch.total_record_count);
    if batch.total_record_count > retained_count && !block.retention_overflow {
        block.retention_overflow = true;
        block.overflow_line_index = Some(block.lines.len());
        let _ = batch.retained_bytes_after;
    }
    let dirty = first_entry_id.or_else(|| command_block_dirty_entry_id(block));
    request_transcript_paint(runtime, dirty);
    Ok(first_entry_id)
}

/// Writes one command-output chunk.
pub fn write_command_output_chunk<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    styles: Styles<'a>,
    stream: Stream,
    text: &[u8],
    record: bool,
) -> Result<(), CommandOutputRuntimeError> {
    write_command_output_chunk_for_lifecycle(runtime, styles, None, stream, text, record)
}

/// Writes one chunk for a tool lifecycle.
pub fn write_command_output_chunk_for_lifecycle<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    styles: Styles<'a>,
    lifecycle_id: Option<&ToolLifecycleId>,
    stream: Stream,
    text: &[u8],
    record: bool,
) -> Result<(), CommandOutputRuntimeError> {
    if text.is_empty() {
        return Ok(());
    }
    write_command_output_chunk_uncommitted(runtime, styles, lifecycle_id, stream, text, record).map(|_| ())
}

/// Writes one chunk without an owner-level transaction.
pub fn write_command_output_chunk_uncommitted<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    styles: Styles<'a>,
    lifecycle_id: Option<&ToolLifecycleId>,
    stream: Stream,
    text: &[u8],
    record: bool,
) -> Result<Option<u32>, CommandOutputRuntimeError> {
    let mutation = prepare_command_output_mutation(runtime, lifecycle_id, stream, text, record)?;
    apply_prepared_command_output_mutation(runtime, styles, lifecycle_id, stream, text, record, mutation)
}

/// Writes historical output with an explicit timestamp.
pub fn write_command_output_chunk_detached<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    styles: Styles<'a>,
    lifecycle_id: Option<&ToolLifecycleId>,
    stream: Stream,
    text: &[u8],
    record: bool,
    created_at_ms: i64,
) -> Result<Option<u32>, CommandOutputRuntimeError> {
    let mutation = prepare_command_output_mutation(runtime, lifecycle_id, stream, text, record)?;
    apply_prepared_command_output_mutation_at(
        runtime,
        mutation,
        ApplyMutationContext {
            styles,
            lifecycle_id,
            stream,
            text,
            record,
            created_at_ms,
        },
    )
}

/// Finishes the open command block.
pub fn flush_command_output_summary<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    styles: Styles<'a>,
    record: bool,
) -> Result<(), CommandOutputRuntimeError> {
    flush_command_output_summary_for_lifecycle(runtime, styles, None, record)
}

/// Finishes the matching lifecycle's open command block.
pub fn flush_command_output_summary_for_lifecycle<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    styles: Styles<'a>,
    lifecycle_id: Option<&ToolLifecycleId>,
    record: bool,
) -> Result<(), CommandOutputRuntimeError> {
    flush_command_output_summary_uncommitted(runtime, styles, lifecycle_id, record).map(|_| ())
}

/// Returns the open block's lifecycle.
#[must_use]
pub fn open_command_output_lifecycle_id<'runtime>(
    runtime: &'runtime CommandOutputRuntime<'_>,
) -> Option<&'runtime ToolLifecycleId> {
    runtime
        .command_output_display
        .open_command_block
        .and_then(|index| runtime.command_output_blocks.get(index))
        .and_then(|block| block.lifecycle_id.as_ref())
}

/// Returns the earliest entry dirtied by the lifecycle's command block.
#[must_use]
pub fn command_output_dirty_entry_id_for_lifecycle(
    runtime: &CommandOutputRuntime<'_>,
    lifecycle_id: Option<&ToolLifecycleId>,
) -> Option<u32> {
    command_output_block_index_for_lifecycle(runtime, lifecycle_id)
        .and_then(|index| runtime.command_output_blocks.get(index))
        .and_then(command_block_dirty_entry_id)
}

/// Returns the retained block index for one lifecycle, if any.
#[must_use]
pub fn command_output_block_index_for_lifecycle(
    runtime: &CommandOutputRuntime<'_>,
    lifecycle_id: Option<&ToolLifecycleId>,
) -> Option<usize> {
    if let Some(index) = runtime.command_output_display.open_command_block
        && index < runtime.command_output_blocks.len()
        && same_lifecycle_id(runtime.command_output_blocks[index].lifecycle_id.as_ref(), lifecycle_id)
    {
        return Some(index);
    }
    let lifecycle_id = lifecycle_id?;
    runtime
        .command_output_blocks
        .iter()
        .rposition(|block| same_lifecycle_id(block.lifecycle_id.as_ref(), Some(lifecycle_id)))
}

/// Finishes output without an owner-level transaction.
pub fn flush_command_output_summary_uncommitted<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    styles: Styles<'a>,
    lifecycle_id: Option<&ToolLifecycleId>,
    record: bool,
) -> Result<bool, CommandOutputRuntimeError> {
    set_command_output_render_policy(runtime, styles);
    if let Some(index) = runtime.command_output_display.open_command_block {
        if !same_lifecycle_id(runtime.command_output_blocks[index].lifecycle_id.as_ref(), lifecycle_id) {
            return Ok(false);
        }
        finish_command_output_block(runtime, index, record, runtime.created_at_ms)?;
        if record {
            runtime.command_output_display.open_command_block = None;
            seal_command_output_block(runtime, index);
            let changed = sync_command_output_block_entries(runtime);
            runtime.command_output_display = CommandOutputDisplayState::default();
            return Ok(changed);
        }
        remove_command_output_block(runtime, index);
    }
    runtime.command_output_display = CommandOutputDisplayState::default();
    Ok(false)
}

/// Finishes a detached historical block.
pub fn flush_command_output_summary_detached<'a>(
    runtime: &mut CommandOutputRuntime<'a>,
    styles: Styles<'a>,
    lifecycle_id: Option<&ToolLifecycleId>,
    created_at_ms: i64,
) -> Result<(), CommandOutputRuntimeError> {
    set_command_output_render_policy(runtime, styles);
    let Some(index) = runtime.command_output_display.open_command_block else {
        runtime.command_output_display = CommandOutputDisplayState::default();
        return Ok(());
    };
    if !same_lifecycle_id(runtime.command_output_blocks[index].lifecycle_id.as_ref(), lifecycle_id) {
        return Err(CommandOutputRuntimeError::LifecycleMismatch);
    }
    finish_command_output_block(runtime, index, true, created_at_ms)?;
    runtime.command_output_display.open_command_block = None;
    seal_command_output_block(runtime, index);
    runtime.command_output_display = CommandOutputDisplayState::default();
    Ok(())
}

fn finish_command_output_block(
    runtime: &mut CommandOutputRuntime<'_>,
    block_index: usize,
    record: bool,
    created_at_ms: i64,
) -> Result<(), CommandOutputRuntimeError> {
    for stream in [Stream::Stdout, Stream::Stderr] {
        let slot = stream.index();
        let mut decoder = std::mem::take(&mut runtime.command_output_blocks[block_index].decoders[slot]);
        let mut sink = CommandOutputRecordSink {
            runtime,
            block_index,
            stream,
            record,
            created_at_ms,
            first_entry_id: None,
        };
        decoder.finish(&mut sink);
        sink.runtime.command_output_blocks[block_index].decoders[slot] = decoder;
        discard_empty_provisional_record(sink.runtime, block_index, slot);
        let block = &mut sink.runtime.command_output_blocks[block_index];
        block.open_line_indices[slot] = None;
        if block.overflow_open_records[slot] && !block.overflow_record_visible[slot] {
            block.total_lines = block.total_lines.saturating_sub(1);
        }
        block.overflow_open_records[slot] = false;
        block.overflow_record_visible[slot] = false;
    }
    Ok(())
}

fn discard_empty_provisional_record(runtime: &mut CommandOutputRuntime<'_>, block_index: usize, stream_index: usize) {
    let Some(line_index) = runtime.command_output_blocks[block_index].open_line_indices[stream_index] else {
        return;
    };
    let line = &runtime.command_output_blocks[block_index].lines[line_index];
    if line.visible || line.terminated || !line.text.is_empty() {
        return;
    }
    if let Some(entry_id) = line.entry_id {
        remove_raw_entries_by_ids(runtime, &[entry_id]);
        remove_entry_id(&mut runtime.command_output_blocks[block_index].live_entry_ids, entry_id);
        remove_entry_id(
            &mut runtime.command_output_blocks[block_index].source_entry_ids,
            entry_id,
        );
    }
    let block = &mut runtime.command_output_blocks[block_index];
    block.lines.remove(line_index);
    block.total_lines = block.total_lines.saturating_sub(1);
    repair_line_indices(block, line_index);
}

fn repair_line_indices(block: &mut CommandOutputBlock, removed: usize) {
    for index in &mut block.open_line_indices {
        *index = repaired_index(*index, removed);
    }
    block.overflow_line_index = repaired_index(block.overflow_line_index, removed);
}

fn remove_entry_id(ids: &mut Vec<u32>, entry_id: u32) {
    if let Some(index) = ids.iter().position(|candidate| *candidate == entry_id) {
        ids.remove(index);
    }
}

/// Trims one closed retained line and preserves an empty anchor when needed.
pub fn trim_retained_command_output_line(
    runtime: &mut CommandOutputRuntime<'_>,
    block_index: usize,
    line_index: usize,
) -> bool {
    let block = &runtime.command_output_blocks[block_index];
    if block.open_line_indices.contains(&Some(line_index)) {
        return false;
    }
    let line = block.lines[line_index].clone();
    let has_anchor = line
        .entry_id
        .is_some_and(|entry_id| raw_entry_index(runtime, entry_id).is_some());
    runtime.retention_trim_generation += 1;
    let block = &mut runtime.command_output_blocks[block_index];
    block.retained_text_bytes = block.retained_text_bytes.saturating_sub(line.text.len());
    block.lines.remove(line_index);
    repair_line_indices(block, line_index);
    if let Some(entry_id) = line.entry_id {
        remove_entry_id(&mut block.live_entry_ids, entry_id);
        remove_entry_id(&mut block.source_entry_ids, entry_id);
        if has_anchor {
            block.pruned_ranges.push(CommandOutputPrunedRange {
                anchor_entry_id: entry_id,
                start_record: line.record_ordinal,
                end_record: line.record_ordinal.saturating_add(1),
            });
        }
    }
    coalesce_command_output_pruned_ranges(runtime, block_index);
    let block = &mut runtime.command_output_blocks[block_index];
    block.retention_overflow = true;
    block.overflow_line_index = Some(
        block
            .overflow_line_index
            .map_or(line_index, |value| value.min(line_index)),
    );
    true
}

fn ensure_open_command_output_block(
    runtime: &mut CommandOutputRuntime<'_>,
    lifecycle_id: Option<&ToolLifecycleId>,
) -> Result<usize, CommandOutputRuntimeError> {
    if let Some(index) = runtime.command_output_display.open_command_block {
        if !same_lifecycle_id(runtime.command_output_blocks[index].lifecycle_id.as_ref(), lifecycle_id) {
            return Err(CommandOutputRuntimeError::LifecycleMismatch);
        }
        return Ok(index);
    }
    if let Some(lifecycle_id) = lifecycle_id
        && let Some(index) = runtime
            .command_output_blocks
            .iter()
            .rposition(|block| block.entry_id.is_some() && block.lifecycle_id.as_ref() == Some(lifecycle_id))
    {
        runtime.command_output_display.open_command_block = Some(index);
        return Ok(index);
    }
    runtime.command_output_blocks.push(CommandOutputBlock {
        lifecycle_id: lifecycle_id.cloned(),
        ..CommandOutputBlock::default()
    });
    let index = runtime.command_output_blocks.len() - 1;
    runtime.command_output_display.open_command_block = Some(index);
    Ok(index)
}

struct CommandOutputRecordSink<'runtime, 'styles> {
    runtime: &'runtime mut CommandOutputRuntime<'styles>,
    block_index: usize,
    stream: Stream,
    record: bool,
    created_at_ms: i64,
    first_entry_id: Option<u32>,
}

impl CommandOutputRecordSink<'_, '_> {
    fn begin_record(&mut self) {
        let _ = self.ensure_open_record();
    }

    fn ensure_open_record(&mut self) -> Option<usize> {
        let slot = self.stream.index();
        if let Some(index) = self.runtime.command_output_blocks[self.block_index].open_line_indices[slot] {
            return Some(index);
        }
        if self.runtime.command_output_blocks[self.block_index].overflow_open_records[slot] {
            return None;
        }
        let record_ordinal = self.runtime.command_output_blocks[self.block_index].total_lines;
        self.runtime.command_output_blocks[self.block_index].total_lines = record_ordinal.saturating_add(1);
        let descriptor_bytes = size_of::<CommandOutputLine>()
            + if self.record {
                size_of::<TranscriptEntry>() + size_of::<u32>()
            } else {
                0
            };
        if !can_retain(self.runtime, self.block_index, descriptor_bytes) {
            let block = &mut self.runtime.command_output_blocks[self.block_index];
            block.retention_overflow = true;
            block.overflow_line_index.get_or_insert(block.lines.len());
            block.overflow_open_records[slot] = true;
            block.overflow_record_visible[slot] = false;
            return None;
        }
        let entry_id = self.record.then(|| append_raw_entry(self.runtime, self.created_at_ms));
        let block = &mut self.runtime.command_output_blocks[self.block_index];
        if let Some(entry_id) = entry_id {
            block.live_entry_ids.push(entry_id);
            self.first_entry_id.get_or_insert(entry_id);
        }
        block.lines.push(CommandOutputLine {
            stream: self.stream,
            text: Vec::new(),
            record_ordinal,
            entry_id,
            terminated: false,
            visible: false,
        });
        let index = block.lines.len() - 1;
        block.open_line_indices[slot] = Some(index);
        Some(index)
    }
}

impl DecoderSink for CommandOutputRecordSink<'_, '_> {
    fn append_plain_text(&mut self, text: &str) {
        let slot = self.stream.index();
        if self.ensure_open_record().is_none() {
            self.runtime.command_output_blocks[self.block_index].overflow_record_visible[slot] = true;
            return;
        }
        if can_retain(self.runtime, self.block_index, text.len()) {
            self.append_text(text);
            return;
        }
        let mut scalar = [0; 4];
        for character in text.chars() {
            self.append_text(character.encode_utf8(&mut scalar));
            if self.runtime.command_output_blocks[self.block_index].overflow_open_records[slot] {
                break;
            }
        }
    }

    fn append_text(&mut self, text: &str) {
        let slot = self.stream.index();
        let Some(line_index) = self.ensure_open_record() else {
            self.runtime.command_output_blocks[self.block_index].overflow_record_visible[slot] = true;
            return;
        };
        let additional = text.len();
        let block = &mut self.runtime.command_output_blocks[self.block_index];
        block.lines[line_index].visible = true;
        if block.overflow_open_records[slot] {
            return;
        }
        if !can_retain(self.runtime, self.block_index, additional) {
            let block = &mut self.runtime.command_output_blocks[self.block_index];
            block.retention_overflow = true;
            block.overflow_line_index = Some(
                block
                    .overflow_line_index
                    .map_or(line_index, |value| value.min(line_index)),
            );
            block.overflow_open_records[slot] = true;
            return;
        }
        let block = &mut self.runtime.command_output_blocks[self.block_index];
        block.lines[line_index].text.extend_from_slice(text.as_bytes());
        block.retained_text_bytes = block.retained_text_bytes.saturating_add(additional);
    }

    fn finish_line(&mut self) {
        let slot = self.stream.index();
        if let Some(line_index) = self.ensure_open_record() {
            let line = &mut self.runtime.command_output_blocks[self.block_index].lines[line_index];
            line.visible = true;
            line.terminated = true;
        } else {
            self.runtime.command_output_blocks[self.block_index].overflow_record_visible[slot] = true;
        }
        let block = &mut self.runtime.command_output_blocks[self.block_index];
        block.open_line_indices[slot] = None;
        block.overflow_open_records[slot] = false;
        block.overflow_record_visible[slot] = false;
    }

    fn replace_line(&mut self) {
        let slot = self.stream.index();
        let Some(line_index) = self.runtime.command_output_blocks[self.block_index].open_line_indices[slot] else {
            self.runtime.command_output_blocks[self.block_index].overflow_record_visible[slot] = false;
            return;
        };
        let block = &mut self.runtime.command_output_blocks[self.block_index];
        let old_len = block.lines[line_index].text.len();
        block.lines[line_index].text.clear();
        block.lines[line_index].terminated = false;
        block.retained_text_bytes = block.retained_text_bytes.saturating_sub(old_len);
        block.overflow_open_records[slot] = false;
        block.overflow_record_visible[slot] = false;
        if block.overflow_line_index == Some(line_index) && block.total_lines == block.lines.len() {
            block.overflow_line_index = None;
            block.retention_overflow = false;
        }
    }
}

fn can_retain(runtime: &CommandOutputRuntime<'_>, block_index: usize, additional_bytes: usize) -> bool {
    let retained = retained_command_output_bytes(runtime, block_index);
    retained <= runtime.max_retained_transcript_bytes
        && additional_bytes <= runtime.max_retained_transcript_bytes - retained
}

fn retained_command_output_bytes(runtime: &CommandOutputRuntime<'_>, block_index: usize) -> usize {
    if runtime.max_retained_transcript_bytes == usize::MAX {
        0
    } else {
        command_output_block_retained_bytes(&runtime.command_output_blocks[block_index])
    }
}

/// Compares optional lifecycle identities.
#[must_use]
pub fn same_lifecycle_id(lhs: Option<&ToolLifecycleId>, rhs: Option<&ToolLifecycleId>) -> bool {
    lhs == rhs
}

fn seal_command_output_block(runtime: &mut CommandOutputRuntime<'_>, index: usize) {
    let block = &mut runtime.command_output_blocks[index];
    block.source_entry_ids.append(&mut block.live_entry_ids);
    block.entry_id = block
        .source_entry_ids
        .iter()
        .copied()
        .find(|entry_id| runtime.entries.contains_id(*entry_id));
}

fn raw_entry_index(runtime: &CommandOutputRuntime<'_>, id: u32) -> Option<usize> {
    runtime.entries.raw_index_of(id)
}

fn remove_raw_entries_by_ids(runtime: &mut CommandOutputRuntime<'_>, ids: &[u32]) {
    runtime.entries.retain(|entry| !ids.contains(&entry.id()));
}

fn contains_entry_id(ids: &[u32], id: u32) -> bool {
    ids.contains(&id)
}

/// Whether an entry is the anchor for a pruned range.
#[must_use]
pub fn is_pruned_range_anchor(block: &CommandOutputBlock, entry_id: u32) -> bool {
    block
        .pruned_ranges
        .iter()
        .any(|range| range.anchor_entry_id == entry_id)
}

/// Whether a block owns an entry identity.
#[must_use]
pub fn command_block_owns_entry(block: &CommandOutputBlock, entry_id: u32) -> bool {
    block.entry_id == Some(entry_id)
        || is_pruned_range_anchor(block, entry_id)
        || contains_entry_id(&block.live_entry_ids, entry_id)
        || contains_entry_id(&block.source_entry_ids, entry_id)
}

fn command_block_owns_source_position(block: &CommandOutputBlock, entry_id: u32) -> bool {
    command_block_owns_entry(block, entry_id) || block.lines.iter().any(|line| line.entry_id == Some(entry_id))
}

fn command_entries_share_run(
    runtime: &CommandOutputRuntime<'_>,
    block: &CommandOutputBlock,
    lhs: u32,
    rhs: u32,
) -> bool {
    let Some(lhs_index) = raw_entry_index(runtime, lhs) else {
        return false;
    };
    let Some(rhs_index) = raw_entry_index(runtime, rhs) else {
        return false;
    };
    let (start, end) = if lhs_index < rhs_index {
        (lhs_index, rhs_index)
    } else {
        (rhs_index, lhs_index)
    };
    runtime.entries[start + 1..end]
        .iter()
        .all(|entry| command_block_owns_source_position(block, entry.id()))
}

/// Merges adjacent pruned ranges that remain adjacent in transcript order.
pub fn coalesce_command_output_pruned_ranges(runtime: &mut CommandOutputRuntime<'_>, block_index: usize) -> bool {
    let mut changed = false;
    let mut left_index = 0;
    while left_index < runtime.command_output_blocks[block_index].pruned_ranges.len() {
        let mut right_index = left_index + 1;
        while right_index < runtime.command_output_blocks[block_index].pruned_ranges.len() {
            let left = runtime.command_output_blocks[block_index].pruned_ranges[left_index];
            let right = runtime.command_output_blocks[block_index].pruned_ranges[right_index];
            let adjacent = left.end_record == right.start_record || right.end_record == left.start_record;
            let block = &runtime.command_output_blocks[block_index];
            if !adjacent || !command_entries_share_run(runtime, block, left.anchor_entry_id, right.anchor_entry_id) {
                right_index += 1;
                continue;
            }
            let keep_right =
                block.entry_id == Some(right.anchor_entry_id) && block.entry_id != Some(left.anchor_entry_id);
            let (retained, removed) = if keep_right {
                (right.anchor_entry_id, left.anchor_entry_id)
            } else {
                (left.anchor_entry_id, right.anchor_entry_id)
            };
            runtime.command_output_blocks[block_index].pruned_ranges[left_index] = CommandOutputPrunedRange {
                anchor_entry_id: retained,
                start_record: left.start_record.min(right.start_record),
                end_record: left.end_record.max(right.end_record),
            };
            runtime.command_output_blocks[block_index]
                .pruned_ranges
                .remove(right_index);
            remove_raw_entries_by_ids(runtime, &[removed]);
            if runtime.command_output_blocks[block_index].entry_id == Some(removed) {
                runtime.command_output_blocks[block_index].entry_id = Some(retained);
            }
            for detail in &mut runtime.tool_details {
                if detail.command_output_entry_id == Some(removed) {
                    detail.command_output_entry_id = Some(retained);
                }
            }
            changed = true;
        }
        left_index += 1;
    }
    changed
}

#[derive(Clone, Copy, Debug, Default)]
struct CompactLinePlan {
    visible_rows: usize,
    hidden: bool,
}

/// Builds the compact projection for a command block.
#[must_use]
pub fn render_compact_command_output(
    block: &CommandOutputBlock,
    policy: CommandOutputRenderPolicy<'_>,
    columns: u16,
) -> CommandOutputProjection {
    render_compact_command_output_with_process_presentation(block, policy, columns, None)
}

/// Builds compact output with an optional terminal process row.
#[must_use]
pub fn render_compact_command_output_with_process_presentation(
    block: &CommandOutputBlock,
    policy: CommandOutputRenderPolicy<'_>,
    columns: u16,
    process_presentation: Option<CommandProcessOutcome>,
) -> CommandOutputProjection {
    let mut projection = CommandOutputProjection::default();
    let mut plans = vec![CompactLinePlan::default(); block.lines.len()];
    let mut remaining_rows = if columns == 0 {
        0
    } else {
        COMPACT_OUTPUT_ROW_LIMIT.saturating_sub(usize::from(process_presentation.is_some()))
    };
    let mut hidden_records = block.total_lines.saturating_sub(block.lines.len());
    let final_position = final_command_output_position(block);
    if columns > 0 {
        for (index, line) in block.lines.iter().enumerate() {
            if !line.visible {
                continue;
            }
            if remaining_rows == 0 {
                plans[index].hidden = true;
                hidden_records += 1;
                continue;
            }
            let prefix = wrap_literal_command_output_prefix(&line.text, columns, remaining_rows);
            plans[index].visible_rows = hard_line_count(&prefix.bytes);
            remaining_rows = remaining_rows.saturating_sub(plans[index].visible_rows);
            plans[index].hidden =
                prefix.has_more || (block.retention_overflow && block.overflow_line_index == Some(index));
            hidden_records += usize::from(plans[index].hidden);
        }
    }
    let terminal_hidden = if columns > 0 { hidden_records } else { 0 };
    let terminal_process = if columns > 0 { process_presentation } else { None };
    for (index, line) in block.lines.iter().enumerate() {
        let Some(entry_id) = command_output_line_entry_id(block, index) else {
            continue;
        };
        let final_line = final_position == Some(CompactFinalPosition::Line(index));
        let has_content =
            plans[index].visible_rows > 0 || (final_line && (terminal_hidden > 0 || terminal_process.is_some()));
        if has_content && !projection.bytes.is_empty() {
            projection.bytes.push(b'\n');
        }
        let byte_start = projection.bytes.len();
        if plans[index].visible_rows > 0 {
            let prefix = wrap_literal_command_output_prefix(&line.text, columns, plans[index].visible_rows);
            append_dimmed_command_rows(&mut projection.bytes, policy.styles, &prefix.bytes, false);
        }
        if final_line {
            append_compact_terminal_rows(
                &mut projection.bytes,
                policy.styles,
                columns,
                byte_start,
                terminal_process,
                terminal_hidden,
            );
        }
        projection.entries.push(CommandOutputEntryProjection {
            entry_id,
            byte_start,
            byte_end: projection.bytes.len(),
        });
    }
    for (index, range) in block.pruned_ranges.iter().enumerate() {
        let final_range = final_position == Some(CompactFinalPosition::PrunedRange(index));
        let has_content = final_range && (terminal_hidden > 0 || terminal_process.is_some());
        if has_content && !projection.bytes.is_empty() {
            projection.bytes.push(b'\n');
        }
        let byte_start = projection.bytes.len();
        if has_content {
            append_compact_terminal_rows(
                &mut projection.bytes,
                policy.styles,
                columns,
                byte_start,
                terminal_process,
                terminal_hidden,
            );
        }
        projection.entries.push(CommandOutputEntryProjection {
            entry_id: range.anchor_entry_id,
            byte_start,
            byte_end: projection.bytes.len(),
        });
    }
    projection
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CompactFinalPosition {
    Line(usize),
    PrunedRange(usize),
}

fn final_command_output_position(block: &CommandOutputBlock) -> Option<CompactFinalPosition> {
    let mut best_end = 0;
    let mut best = None;
    for (index, line) in block.lines.iter().enumerate() {
        if command_output_line_entry_id(block, index).is_none() {
            continue;
        }
        let ordinal = if index > 0 && line.record_ordinal == 0 {
            index
        } else {
            line.record_ordinal
        };
        let end = ordinal.saturating_add(1);
        if best.is_none() || end >= best_end {
            best_end = end;
            best = Some(CompactFinalPosition::Line(index));
        }
    }
    for (index, range) in block.pruned_ranges.iter().enumerate() {
        if best.is_none() || range.end_record >= best_end {
            best_end = range.end_record;
            best = Some(CompactFinalPosition::PrunedRange(index));
        }
    }
    best
}

fn append_compact_terminal_rows(
    output: &mut Vec<u8>,
    styles: Styles<'_>,
    columns: u16,
    entry_start: usize,
    process: Option<CommandProcessOutcome>,
    hidden_records: usize,
) {
    if let Some(process) = process {
        if output.len() > entry_start {
            output.push(b'\n');
        }
        append_dimmed_command_rows(output, styles, &process_status_row(process, columns), false);
    }
    if hidden_records > 0 {
        if output.len() > entry_start {
            output.push(b'\n');
        }
        append_dimmed_command_rows(output, styles, &folded_hint(hidden_records, columns), false);
    }
}

/// Finds process presentation associated with a block.
#[must_use]
pub fn process_presentation_for_block(
    runtime: &CommandOutputRuntime<'_>,
    block: &CommandOutputBlock,
) -> Option<CommandProcessOutcome> {
    runtime.tool_details.iter().find_map(|detail| {
        if !detail.is_captured_command() {
            return None;
        }
        let lifecycle_match =
            detail.lifecycle_id.is_some() && block.lifecycle_id.is_some() && detail.lifecycle_id == block.lifecycle_id;
        let entry_match = detail.command_output_entry_id.is_some() && detail.command_output_entry_id == block.entry_id;
        (lifecycle_match || entry_match)
            .then_some(detail.command_process_presentation)
            .flatten()
    })
}

fn command_output_line_entry_id(block: &CommandOutputBlock, index: usize) -> Option<u32> {
    block.lines[index]
        .entry_id
        .or_else(|| block.source_entry_ids.get(index).copied())
        .or_else(|| block.live_entry_ids.get(index).copied())
        .or(if index == 0 { block.entry_id } else { None })
}

fn hard_line_count(bytes: &[u8]) -> usize {
    usize::from(!bytes.is_empty()) + bytes.iter().filter(|byte| **byte == b'\n').count()
}

fn append_dimmed_command_rows(output: &mut Vec<u8>, styles: Styles<'_>, bytes: &[u8], primary_gutter: bool) {
    if bytes.is_empty() {
        return;
    }
    for (index, segment) in bytes.split_inclusive(|byte| *byte == b'\n').enumerate() {
        if index > 0 && !output.ends_with(b"\n") {
            output.push(b'\n');
        }
        let newline = segment.ends_with(b"\n");
        let row = segment.strip_suffix(b"\n").unwrap_or(segment);
        if primary_gutter && row.starts_with("│".as_bytes()) {
            output.extend_from_slice(styles.reset_style);
            output.extend_from_slice("│".as_bytes());
            output.extend_from_slice(styles.dim_style);
            output.extend_from_slice(&row["│".len()..]);
        } else {
            output.extend_from_slice(styles.dim_style);
            output.extend_from_slice(row);
        }
        output.extend_from_slice(styles.reset_style);
        if newline {
            output.push(b'\n');
        }
    }
}

fn folded_hint(hidden_records: usize, columns: u16) -> Vec<u8> {
    let noun = if hidden_records == 1 { "line" } else { "lines" };
    let candidates = [
        format!("│ … {hidden_records} {noun} more (ctrl+o to view)"),
        format!("│ … {hidden_records} more (ctrl+o)"),
        format!("│ … {hidden_records} more"),
    ];
    candidates
        .iter()
        .find(|candidate| visible_width_ignoring_ansi(candidate) <= usize::from(columns))
        .map_or_else(
            || {
                prefix_by_width_ignoring_ansi(&candidates[2], usize::from(columns))
                    .as_bytes()
                    .to_vec()
            },
            |candidate| candidate.as_bytes().to_vec(),
        )
}

fn process_status_row(presentation: CommandProcessOutcome, columns: u16) -> Vec<u8> {
    let full = match presentation {
        CommandProcessOutcome::Exited { code } => format!("│ exit code {code}"),
        CommandProcessOutcome::Signaled { signal } => format!("│ signal {signal}"),
        CommandProcessOutcome::TimedOut => "│ timed out".to_owned(),
        CommandProcessOutcome::OutputCaptureFailed => "│ output capture failed".to_owned(),
    };
    prefix_by_width_ignoring_ansi(&full, usize::from(columns))
        .as_bytes()
        .to_vec()
}

/// Renders one uncapped command record.
#[must_use]
pub fn render_full_command_output_record(styles: Styles<'_>, text: &[u8], columns: u16) -> Vec<u8> {
    let wrapped = wrap_literal_command_output(text, columns);
    let mut output = Vec::new();
    append_dimmed_command_rows(&mut output, styles, &wrapped, false);
    output.push(b'\n');
    output
}

/// Renders one uncapped command record while preserving the primary gutter style.
#[must_use]
pub fn render_command_output_record_with_primary_gutter(styles: Styles<'_>, text: &[u8], columns: u16) -> Vec<u8> {
    let wrapped = wrap_literal_command_output(text, columns);
    let mut output = Vec::new();
    append_dimmed_command_rows(&mut output, styles, &wrapped, true);
    output.push(b'\n');
    output
}

enum RawEntryPositions {
    Empty,
    Dense {
        first_id: u32,
        positions: Vec<Option<usize>>,
    },
    Sparse(HashMap<u32, usize>),
}

impl RawEntryPositions {
    fn new(entries: &[TranscriptEntry]) -> Self {
        let mut raw_ids = entries.iter().filter_map(|entry| match entry {
            TranscriptEntry::RawBytes { id, .. } => Some(*id),
            _ => None,
        });
        let Some(first) = raw_ids.next() else {
            return Self::Empty;
        };
        let mut minimum = first;
        let mut maximum = first;
        let mut count = 1usize;
        for id in raw_ids {
            minimum = minimum.min(id);
            maximum = maximum.max(id);
            count += 1;
        }
        let span = u64::from(maximum) - u64::from(minimum) + 1;
        if let Ok(span) = usize::try_from(span)
            && span <= count.saturating_mul(2)
        {
            let mut positions = vec![None; span];
            for (index, entry) in entries.iter().enumerate() {
                if let TranscriptEntry::RawBytes { id, .. } = entry
                    && let Ok(offset) = usize::try_from(*id - minimum)
                {
                    positions[offset].get_or_insert(index);
                }
            }
            Self::Dense {
                first_id: minimum,
                positions,
            }
        } else {
            let mut positions = HashMap::new();
            for (index, entry) in entries.iter().enumerate() {
                if let TranscriptEntry::RawBytes { id, .. } = entry {
                    positions.entry(*id).or_insert(index);
                }
            }
            Self::Sparse(positions)
        }
    }

    fn get(&self, id: u32) -> Option<usize> {
        match self {
            Self::Empty => None,
            Self::Dense { first_id, positions } => {
                let offset = usize::try_from(id.checked_sub(*first_id)?).ok()?;
                positions.get(offset).copied().flatten()
            }
            Self::Sparse(positions) => positions.get(&id).copied(),
        }
    }
}

/// Synchronizes retained raw entries with compact block projections.
pub fn sync_command_output_block_entries(runtime: &mut CommandOutputRuntime<'_>) -> bool {
    if runtime.command_output_blocks.is_empty() {
        return false;
    }
    let raw_entries = RawEntryPositions::new(&runtime.entries);
    let mut changed = false;
    let columns = if runtime.columns > 0 { runtime.columns } else { 80 };
    for block_index in 0..runtime.command_output_blocks.len() {
        let process = process_presentation_for_block(runtime, &runtime.command_output_blocks[block_index]);
        let projection = render_compact_command_output_with_process_presentation(
            &runtime.command_output_blocks[block_index],
            runtime.command_output_render,
            columns,
            process,
        );
        for entry in projection.entries {
            let Some(entry_index) = raw_entries.get(entry.entry_id) else {
                continue;
            };
            let desired = &projection.bytes[entry.byte_start..entry.byte_end];
            if let TranscriptEntry::RawBytes { bytes, class, .. } = &mut *runtime.entries.get_mut(entry_index) {
                *class = RawEntryClass::CommandOutput;
                if bytes != desired {
                    *bytes = desired.to_vec();
                    changed = true;
                }
            }
        }
    }
    changed
}

fn append_raw_entry(runtime: &mut CommandOutputRuntime<'_>, created_at_ms: i64) -> u32 {
    let entry_id = runtime.next_entry_id;
    runtime.next_entry_id = runtime.next_entry_id.wrapping_add(1);
    runtime.entries.push(TranscriptEntry::RawBytes {
        id: entry_id,
        created_at_ms,
        inline_hidden: false,
        bytes: Vec::new(),
        class: RawEntryClass::CommandOutput,
        lifecycle_pinned: false,
    });
    entry_id
}

fn command_block_dirty_entry_id(block: &CommandOutputBlock) -> Option<u32> {
    block
        .entry_id
        .or_else(|| block.live_entry_ids.first().copied())
        .or_else(|| block.source_entry_ids.first().copied())
        .or_else(|| block.lines.iter().find_map(|line| line.entry_id))
}

fn request_transcript_paint(runtime: &mut CommandOutputRuntime<'_>, entry_id: Option<u32>) {
    runtime.transcript_dirty = true;
    runtime.dirty_entry_id = match (runtime.dirty_entry_id, entry_id) {
        (Some(current), Some(candidate)) => Some(current.min(candidate)),
        (None, candidate) => candidate,
        (current, None) => current,
    };
}

#[cfg(test)]
mod tests;
