//! Retained state for the full-transcript screen.
//!
//! It owns projection composition, width-aware row walking, persisted-result paging, command
//! replay decoding, expanded detail and viewport extraction.

use crate::transcript_measure::ansi_sequence_end;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use crate::assistant_wrap::LITERAL_COMMAND_ZERO_WIDTH_ROW_BYTE_LIMIT;
use crate::assistant_wrap::wrap_literal_tool_output_interruptible;
use crate::build_checkpoint::{self, BuildCheckpoint, BuildCheckpointError};
use crate::code_highlight::Theme as CodeHighlightTheme;
use crate::command_output_runtime::{
    CommandOutputBlock, CommandOutputPrunedRange, command_block_owns_entry,
    render_command_output_record_with_primary_gutter,
};
use crate::tool_group_projection::{self, ProjectionAction, SummaryStyle};
use crate::transcript_blocks::{
    self, FullDetailAppend, FullPresentationSink, RawEntryClass, Styles, ToolDetailRecord, TranscriptBlockKind,
    TranscriptEntry,
};
use thiserror::Error;
use trogonai_harness_output::{FullTranscriptKind as FullTranscriptMetadataKind, format_header};
use trogonai_harness_session::child_store::{
    ChildStoreError, ManagedChildKind, ManagedFile, ManagedName, SessionChildCapability,
};
use trogonai_harness_text::TerminalSafeEncoder;
use trogonai_harness_text::diff::{DIFF_BLOCK_END_PREFIX, DIFF_BLOCK_START_PREFIX, marked_diff_block_id};
use trogonai_harness_text::width;
use trogonai_harness_tooling::command_output::{
    Decoder, DecoderSink, Stream, canonicalize_foreground_result, valid_foreground_status,
};
use trogonai_harness_tooling::command_replay::{ReplayError, ReplaySpoolStore, SpoolReader};
use trogonai_harness_tooling::content_for_display;
use trogonai_harness_tools::result_store::{
    FULL_READ_CHUNK_BYTES, ResultHandle, ResultReader, ResultStoreError, open_reader,
};
use trogonai_harness_types::{CommandOutputReplay, CommandProcessOutcome, ToolLifecycleId};

mod constants;
use constants::{COMMAND_RECORD_EXACT_BYTES, REVIEW_DETAIL_LINE_LIMIT};

/// Failure while measuring or extracting a projection window.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum ProjectionError {
    /// Input arrived while bounded projection work was running.
    #[error(transparent)]
    InputPending(#[from] BuildCheckpointError),
    /// A zero-sized viewport cannot be rendered.
    #[error("projection viewport dimensions must be non-zero")]
    InvalidViewport,
    /// The selected viewport has no room for another row.
    #[error("projection viewport is full")]
    WindowFilled,
    /// Retained command record ordinals moved backwards.
    #[error("command projection record ordinals are inconsistent")]
    CommandProjectionOrdinalMismatch,
    /// The prepared viewport window exceeded its output byte cap.
    #[error("projection window output exceeds the byte cap")]
    PreparedWindowTooLarge,
}

/// Resolves retained full diffs without coupling the transcript screen to
/// their owner.
pub trait FullDiffResolver {
    /// Returns full diff bytes for an inline marker.
    fn full_for_marker(&self, id: u32) -> Option<&[u8]>;

    /// Whether full diff content already presents a tool lifecycle's semantic
    /// arguments.
    fn has_full_for_lifecycle(&self, lifecycle_id: &ToolLifecycleId) -> bool;
}

/// Selects a viewport offset from the measurement produced in the same walk.
pub trait ViewportOffsetSelector {
    /// Chooses the first visible row.
    fn select_offset(&mut self, measurement: &ProjectionMeasurement, visible_rows: u16) -> u32;
}

/// Amount of tool detail included in a full-transcript projection.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DetailDepth {
    /// A bounded summary suitable for review.
    Review,
    /// All retained detail.
    #[default]
    Full,
}

/// Geometry at the beginning of a projection segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProjectionCheckpoint {
    /// Zero-based visual row.
    pub row: u32,
    /// One-based terminal column.
    pub column: u16,
    /// Whether the current row already contains bytes.
    pub row_has_bytes: bool,
}

impl Default for ProjectionCheckpoint {
    fn default() -> Self {
        Self {
            row: 0,
            column: 1,
            row_has_bytes: false,
        }
    }
}

/// Segment and geometry from which a viewport walk can resume.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ProjectionWindowStart {
    /// Segment at which the walk resumes.
    pub segment_index: usize,
    /// Geometry immediately before that segment.
    pub checkpoint: ProjectionCheckpoint,
}

/// Measured row for one retained transcript item.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProjectionItemRow {
    /// Transcript entry identity.
    pub entry_id: u32,
    /// Zero-based visual row.
    pub row: u32,
}

/// Geometry measured for a projection.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProjectionMeasurement {
    /// Number of occupied visual rows.
    pub total_rows: u32,
    /// Row containing the selected anchor.
    pub anchor_row: Option<u32>,
    /// Rows at which retained transcript entries begin.
    pub item_rows: Vec<ProjectionItemRow>,
}

/// Kind of persisted result represented by one projection segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoredResultKind {
    /// Ordinary tool result sidecar.
    ToolResult,
    /// Finished command result envelope.
    CommandResult,
    /// Raw command artifact.
    CommandArtifact,
    /// Ordered command replay.
    CommandReplay,
}

/// Descriptor for content retained outside the transcript.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredResult {
    /// Stored representation.
    pub kind: StoredResultKind,
    /// Store handle.
    pub handle: String,
    /// Bounded fallback retained with the transcript.
    pub preview: Option<String>,
    /// Framed replay size.
    pub framed_bytes: usize,
    /// Result sidecar used if the primary source is unavailable.
    pub fallback_handle: Option<String>,
    /// Artifact used if replay is unavailable.
    pub fallback_artifact_handle: Option<String>,
    /// Retained command presentation used after degradation.
    pub retained_command_fallback: Option<Vec<u8>>,
    /// Whether the retained fallback is already review-bounded.
    pub retained_command_fallback_is_bounded_review: bool,
    /// Inclusive first command record.
    pub start_record: usize,
    /// Exclusive last command record.
    pub end_record: Option<usize>,
    /// Whether all persisted sources are unavailable.
    pub unavailable: bool,
    /// Whether required replay evidence was unavailable.
    pub required_replay_unavailable: bool,
    /// Detail depth used to render this segment.
    pub detail_depth: DetailDepth,
    /// Prefix placed on each logical line.
    pub line_prefix: Vec<u8>,
}

/// Byte range presented from a persisted result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StoredResultRange {
    /// Inclusive first byte.
    pub start: usize,
    /// Exclusive last byte.
    pub end: usize,
}

/// A command artifact opened for bounded range reads.
#[derive(Debug)]
pub struct CommandArtifactReader {
    file: ManagedFile,
    size: usize,
}

/// A persisted result opened without loading it whole.
pub enum StoredResultReader {
    /// A normal retained tool result.
    ToolResult(ResultReader),
    /// A retained foreground command envelope.
    CommandResult(ResultReader),
    /// A command artifact.
    CommandArtifact(CommandArtifactReader),
    /// A framed command replay.
    CommandReplay {
        /// Framed replay reader.
        reader: SpoolReader,
        /// Framed representation size.
        size: usize,
    },
    #[cfg(test)]
    /// In-memory reader used to exercise paging independently of host storage.
    InMemory(Vec<u8>),
}

/// Failures opening or paging persisted transcript content.
#[derive(Debug, Error)]
pub enum StoredResultReadError {
    /// Input arrived during bounded paging work.
    #[error(transparent)]
    InputPending(#[from] BuildCheckpointError),
    /// A result handle is not valid.
    #[error("invalid stored result handle")]
    InvalidHandle,
    /// A managed session child could not be read.
    #[error(transparent)]
    Session(#[from] ChildStoreError),
    /// A tool result could not be read.
    #[error(transparent)]
    Result(#[from] ResultStoreError),
    /// A replay spool could not be read.
    #[error(transparent)]
    Replay(#[from] ReplayError),
    /// Replay storage was not provided.
    #[error("command replay storage is unavailable")]
    ReplayStoreUnavailable,
    /// A replay cannot be read as arbitrary byte pages.
    #[error("command replay does not support arbitrary page reads")]
    InvalidReplayPageRead,
    /// A bounded reader ended before its advertised size.
    #[error("stored result ended unexpectedly")]
    UnexpectedEnd,
    /// A foreground command result has an invalid envelope.
    #[error("invalid command result envelope")]
    InvalidCommandResultEnvelope,
    /// This persisted result is not command output.
    #[error("stored result is not command output")]
    NotCommandStoredResult,
    /// A retained command record was absent from one of the replay passes.
    #[error("command projection record is missing")]
    CommandProjectionRecordMissing,
    /// Independent replay passes disagreed about a record rewrite generation.
    #[error("command projection generation mismatch")]
    CommandProjectionGenerationMismatch,
    /// Persisted content was requested without a session child capability.
    #[error("stored result capability is unavailable")]
    CapabilityUnavailable,
    /// Projection geometry failed while paging a stored segment.
    #[error(transparent)]
    Projection(#[from] ProjectionError),
}

/// Failure while walking a projection that can contain persisted segments.
#[derive(Debug, Error)]
pub enum ProjectionRenderError {
    /// Projection geometry or interruption failed.
    #[error(transparent)]
    Projection(#[from] ProjectionError),
    /// A persisted segment could not be read after its fallback chain ended.
    #[error(transparent)]
    StoredResult(#[from] StoredResultReadError),
}

impl StoredResultReader {
    /// Size of the persisted representation.
    #[must_use]
    pub fn size(&self) -> usize {
        match self {
            Self::ToolResult(reader) | Self::CommandResult(reader) => reader.size(),
            Self::CommandArtifact(reader) => reader.size,
            Self::CommandReplay { size, .. } => *size,
            #[cfg(test)]
            Self::InMemory(bytes) => bytes.len(),
        }
    }

    /// Reads at most one bounded page.
    pub async fn read_page(&mut self, offset: usize, max_bytes: usize) -> Result<Vec<u8>, StoredResultReadError> {
        match self {
            Self::ToolResult(reader) | Self::CommandResult(reader) => Ok(reader.read_page(offset, max_bytes).await?),
            Self::CommandArtifact(reader) => {
                let len = max_bytes.min(reader.size.saturating_sub(offset));
                Ok(reader.file.read_range(offset as u64, len).await?)
            }
            Self::CommandReplay { .. } => Err(StoredResultReadError::InvalidReplayPageRead),
            #[cfg(test)]
            Self::InMemory(bytes) => {
                let start = offset.min(bytes.len());
                let end = bytes.len().min(start.saturating_add(max_bytes));
                Ok(bytes[start..end].to_vec())
            }
        }
    }
}

/// Opens any persisted source selected for one projection segment.
pub async fn open_stored_result_reader(
    capability: &mut SessionChildCapability,
    replay_store: Option<&dyn ReplaySpoolStore>,
    stored: &StoredResult,
) -> Result<StoredResultReader, StoredResultReadError> {
    match stored.kind {
        StoredResultKind::ToolResult | StoredResultKind::CommandResult => {
            let handle = ResultHandle::parse(&stored.handle).map_err(|_| StoredResultReadError::InvalidHandle)?;
            let reader = open_reader(capability, &handle).await?;
            Ok(if stored.kind == StoredResultKind::ToolResult {
                StoredResultReader::ToolResult(reader)
            } else {
                StoredResultReader::CommandResult(reader)
            })
        }
        StoredResultKind::CommandArtifact => {
            let name = ManagedName::new(stored.handle.clone())?;
            let file = capability
                .open_file_read_only(ManagedChildKind::CommandArtifacts, &name)
                .await?;
            let size = usize::try_from(file.stat().await?.size).map_err(|_| StoredResultReadError::UnexpectedEnd)?;
            Ok(StoredResultReader::CommandArtifact(CommandArtifactReader {
                file,
                size,
            }))
        }
        StoredResultKind::CommandReplay => {
            let store = replay_store.ok_or(StoredResultReadError::ReplayStoreUnavailable)?;
            let descriptor = trogonai_harness_types::CommandOutputReplayDescriptor {
                handle: stored.handle.clone(),
                framed_bytes: stored.framed_bytes,
            };
            let reader = SpoolReader::open(store, &descriptor).await?;
            Ok(StoredResultReader::CommandReplay {
                reader,
                size: stored.framed_bytes,
            })
        }
    }
}

/// Lazily pages a persisted result while searching byte offsets.
pub struct PagedReaderCursor<'reader> {
    reader: &'reader mut StoredResultReader,
    page: Vec<u8>,
    page_start: usize,
}

impl<'reader> PagedReaderCursor<'reader> {
    /// Creates a cursor over one reader.
    pub fn new(reader: &'reader mut StoredResultReader) -> Self {
        Self {
            reader,
            page: Vec::new(),
            page_start: 0,
        }
    }

    /// Returns one byte, paging as needed.
    pub async fn byte_at(&mut self, offset: usize) -> Result<u8, StoredResultReadError> {
        if offset >= self.reader.size() {
            return Err(StoredResultReadError::UnexpectedEnd);
        }
        self.ensure_page(offset).await?;
        Ok(self.page[offset - self.page_start])
    }

    /// Checks whether bytes at an absolute offset match.
    pub async fn starts_with_at(&mut self, offset: usize, expected: &[u8]) -> Result<bool, StoredResultReadError> {
        let Some(end) = offset.checked_add(expected.len()) else {
            return Ok(false);
        };
        if end > self.reader.size() {
            return Ok(false);
        }
        for (index, expected_byte) in expected.iter().enumerate() {
            if self.byte_at(offset + index).await? != *expected_byte {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Finds a byte sequence from an absolute offset.
    pub async fn find_from<F>(
        &mut self,
        start: usize,
        needle: &[u8],
        mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Option<usize>, StoredResultReadError>
    where
        F: FnMut() -> bool,
    {
        if needle.is_empty() {
            return Ok(Some(start));
        }
        for offset in start..self.reader.size() {
            build_checkpoint::tick(checkpoint.as_deref_mut())?;
            if self.starts_with_at(offset, needle).await? {
                return Ok(Some(offset));
            }
        }
        Ok(None)
    }

    async fn ensure_page(&mut self, offset: usize) -> Result<(), StoredResultReadError> {
        if offset >= self.page_start && offset < self.page_start + self.page.len() {
            return Ok(());
        }
        self.page_start = offset;
        self.page = self
            .reader
            .read_page(
                offset,
                FULL_READ_CHUNK_BYTES.min(self.reader.size().saturating_sub(offset)),
            )
            .await?;
        if self.page.is_empty() {
            return Err(StoredResultReadError::UnexpectedEnd);
        }
        Ok(())
    }
}

/// One stdout or stderr body inside a foreground command result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandBodyRange {
    /// Stream that owns the body.
    pub stream: Stream,
    /// Inclusive first byte.
    pub start: usize,
    /// Exclusive last byte.
    pub end: usize,
}

/// The at-most-two stream bodies in a foreground result.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandBodyRanges {
    items: Vec<CommandBodyRange>,
}

impl CommandBodyRanges {
    fn append(&mut self, range: CommandBodyRange) {
        debug_assert!(self.items.len() < 2);
        self.items.push(range);
    }

    /// Parsed stream bodies.
    #[must_use]
    pub fn as_slice(&self) -> &[CommandBodyRange] {
        &self.items
    }
}

/// Locates stdout and stderr bodies without loading the result whole.
pub async fn command_result_body_ranges<F>(
    reader: &mut StoredResultReader,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<CommandBodyRanges, StoredResultReadError>
where
    F: FnMut() -> bool,
{
    let reader_size = reader.size();
    let mut cursor = PagedReaderCursor::new(reader);
    let status_end = cursor
        .find_from(0, b"\n", checkpoint.as_deref_mut())
        .await?
        .ok_or(StoredResultReadError::InvalidCommandResultEnvelope)?;
    if status_end > 64 {
        return Err(StoredResultReadError::InvalidCommandResultEnvelope);
    }
    let mut status = Vec::with_capacity(status_end);
    for index in 0..status_end {
        status.push(cursor.byte_at(index).await?);
    }
    if !std::str::from_utf8(&status).is_ok_and(valid_foreground_status) {
        return Err(StoredResultReadError::InvalidCommandResultEnvelope);
    }
    let mut offset = status_end + 1;
    if cursor.starts_with_at(offset, b"(no output)\n").await? {
        if offset + b"(no output)\n".len() != reader_size {
            return Err(StoredResultReadError::InvalidCommandResultEnvelope);
        }
        return Ok(CommandBodyRanges::default());
    }

    let mut ranges = CommandBodyRanges::default();
    for stream in [Stream::Stdout, Stream::Stderr] {
        let open = format!("<{}>\n", stream.label());
        if !cursor.starts_with_at(offset, open.as_bytes()).await? {
            continue;
        }
        let body_start = offset + open.len();
        let close = format!("\n</{}>\n", stream.label());
        let close_start = cursor
            .find_from(body_start, close.as_bytes(), checkpoint.as_deref_mut())
            .await?
            .ok_or(StoredResultReadError::InvalidCommandResultEnvelope)?;
        ranges.append(CommandBodyRange {
            stream,
            start: body_start,
            end: close_start,
        });
        offset = close_start + close.len();
    }
    if ranges.items.is_empty() || offset != reader_size {
        return Err(StoredResultReadError::InvalidCommandResultEnvelope);
    }
    Ok(ranges)
}

/// One decoded command-output frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandFrame {
    /// Stream that produced the payload.
    pub stream: Stream,
    /// Raw payload bytes.
    pub payload: Vec<u8>,
}

/// Pages the stream body ranges of a command result or artifact.
pub struct RangedCommandFrameReader {
    reader: StoredResultReader,
    ranges: CommandBodyRanges,
    range_index: usize,
    offset: usize,
}

impl RangedCommandFrameReader {
    /// Reads the next bounded stream page.
    pub async fn next(&mut self) -> Result<Option<CommandFrame>, StoredResultReadError> {
        while let Some(range) = self.ranges.items.get(self.range_index).copied() {
            if self.offset == 0 {
                self.offset = range.start;
            }
            if self.offset >= range.end {
                self.range_index += 1;
                self.offset = 0;
                continue;
            }
            let payload = self
                .reader
                .read_page(self.offset, FULL_READ_CHUNK_BYTES.min(range.end - self.offset))
                .await?;
            if payload.is_empty() {
                return Err(StoredResultReadError::UnexpectedEnd);
            }
            self.offset += payload.len();
            return Ok(Some(CommandFrame {
                stream: range.stream,
                payload,
            }));
        }
        Ok(None)
    }
}

/// Reads replay frames or ranged command-result bodies through one interface.
pub enum CommandFrameReader {
    /// Framed replay source.
    Replay(SpoolReader),
    /// Command result or artifact source.
    Ranged(RangedCommandFrameReader),
}

impl CommandFrameReader {
    /// Opens one command source and validates command-result envelopes.
    pub async fn open<F>(
        capability: &mut SessionChildCapability,
        replay_store: Option<&dyn ReplaySpoolStore>,
        stored: &StoredResult,
        checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Self, StoredResultReadError>
    where
        F: FnMut() -> bool,
    {
        let mut reader = match open_stored_result_reader(capability, replay_store, stored).await? {
            StoredResultReader::CommandReplay { reader, .. } => return Ok(Self::Replay(reader)),
            other => other,
        };
        let mut ranges = CommandBodyRanges::default();
        match stored.kind {
            StoredResultKind::CommandResult => {
                ranges = command_result_body_ranges(&mut reader, checkpoint).await?;
            }
            StoredResultKind::CommandArtifact => {
                ranges.append(CommandBodyRange {
                    stream: Stream::Stdout,
                    start: 0,
                    end: reader.size(),
                });
            }
            StoredResultKind::ToolResult => {
                return Err(StoredResultReadError::NotCommandStoredResult);
            }
            StoredResultKind::CommandReplay => unreachable!("handled above"),
        }
        Ok(Self::Ranged(RangedCommandFrameReader {
            reader,
            ranges,
            range_index: 0,
            offset: 0,
        }))
    }

    /// Reads the next frame.
    pub async fn next(&mut self) -> Result<Option<CommandFrame>, StoredResultReadError> {
        match self {
            Self::Replay(reader) => Ok(reader.next().await?.map(|frame| CommandFrame {
                stream: frame.stream,
                payload: frame.payload,
            })),
            Self::Ranged(reader) => reader.next().await,
        }
    }
}

/// One byte tagged with its command stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TaggedCommandByte {
    /// Stream that produced the byte.
    pub stream: Stream,
    /// Raw byte.
    pub byte: u8,
}

/// Flattens command frames into ordered tagged bytes.
pub struct CommandByteReader<'checkpoint, F>
where
    F: FnMut() -> bool,
{
    source: CommandFrameReader,
    checkpoint: Option<&'checkpoint mut BuildCheckpoint<F>>,
    frame: Option<CommandFrame>,
    frame_offset: usize,
}

impl<'checkpoint, F> CommandByteReader<'checkpoint, F>
where
    F: FnMut() -> bool,
{
    /// Starts flattening an already opened command source.
    pub fn new(source: CommandFrameReader, checkpoint: Option<&'checkpoint mut BuildCheckpoint<F>>) -> Self {
        Self {
            source,
            checkpoint,
            frame: None,
            frame_offset: 0,
        }
    }

    /// Opens and starts flattening a persisted command source.
    pub async fn open(
        capability: &mut SessionChildCapability,
        replay_store: Option<&dyn ReplaySpoolStore>,
        stored: &StoredResult,
        checkpoint: Option<&'checkpoint mut BuildCheckpoint<F>>,
    ) -> Result<Self, StoredResultReadError> {
        let source = CommandFrameReader::open(
            capability,
            replay_store,
            stored,
            None::<&mut BuildCheckpoint<fn() -> bool>>,
        )
        .await?;
        Ok(Self::new(source, checkpoint))
    }

    /// Reads the next tagged byte.
    pub async fn next(&mut self) -> Result<Option<TaggedCommandByte>, StoredResultReadError> {
        build_checkpoint::tick(self.checkpoint.as_deref_mut())?;
        loop {
            if let Some(frame) = &self.frame {
                if let Some(byte) = frame.payload.get(self.frame_offset).copied() {
                    self.frame_offset += 1;
                    return Ok(Some(TaggedCommandByte {
                        stream: frame.stream,
                        byte,
                    }));
                }
                self.frame = None;
                self.frame_offset = 0;
            }
            self.frame = self.source.next().await?;
            if self.frame.is_none() {
                return Ok(None);
            }
        }
    }
}

/// Decoder sink that reports record creation and termination.
pub struct RecordOrderSink {
    open: bool,
    created: bool,
}

impl RecordOrderSink {
    fn ensure_open(&mut self) {
        if !self.open {
            self.open = true;
            self.created = true;
        }
    }
}

impl DecoderSink for RecordOrderSink {
    fn append_text(&mut self, _: &str) {
        self.ensure_open();
    }

    fn finish_line(&mut self) {
        self.ensure_open();
        self.open = false;
    }

    fn replace_line(&mut self) {
        self.ensure_open();
    }
}

/// Final rewrite generation and visibility of one logical stream record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecordGeneration {
    /// Final carriage-return rewrite generation.
    pub final_generation: usize,
    /// Whether the record is terminated or visibly non-empty.
    pub valid: bool,
}

/// Decoder sink that tracks carriage-return rewrite generations.
#[derive(Default)]
pub struct StreamGenerationSink {
    open: bool,
    generation: usize,
    visible: bool,
    terminated: bool,
}

impl DecoderSink for StreamGenerationSink {
    fn append_text(&mut self, _: &str) {
        self.open = true;
        self.visible = true;
    }

    fn finish_line(&mut self) {
        self.open = true;
        self.terminated = true;
    }

    fn replace_line(&mut self) {
        self.open = true;
        self.generation += 1;
        self.visible = false;
    }
}

/// Reports command records in the order either stream creates them.
pub struct RecordOrderReader<'checkpoint, F>
where
    F: FnMut() -> bool,
{
    bytes: CommandByteReader<'checkpoint, F>,
    decoders: [Decoder; 2],
    open: [bool; 2],
    pending_byte: Option<TaggedCommandByte>,
    finished: bool,
}

impl<'checkpoint, F> RecordOrderReader<'checkpoint, F>
where
    F: FnMut() -> bool,
{
    /// Starts ordering records from a tagged byte source.
    pub fn new(bytes: CommandByteReader<'checkpoint, F>) -> Self {
        Self {
            bytes,
            decoders: std::array::from_fn(|_| Decoder::default()),
            open: [false; 2],
            pending_byte: None,
            finished: false,
        }
    }

    /// Returns the stream that created the next logical record.
    pub async fn next_record(&mut self) -> Result<Option<Stream>, StoredResultReadError> {
        if self.finished {
            return Ok(None);
        }
        loop {
            if let Some(tagged) = self.pending_byte.take() {
                if self.consume(tagged) {
                    return Ok(Some(tagged.stream));
                }
                continue;
            }
            let Some(tagged) = self.bytes.next().await? else {
                for stream in [Stream::Stdout, Stream::Stderr] {
                    let index = stream.index();
                    let mut sink = RecordOrderSink {
                        open: self.open[index],
                        created: false,
                    };
                    self.decoders[index].finish(&mut sink);
                    self.open[index] = sink.open;
                    if sink.created {
                        self.finished = true;
                        return Ok(Some(stream));
                    }
                }
                self.finished = true;
                return Ok(None);
            };
            let index = tagged.stream.index();
            if !self.open[index] {
                self.open[index] = true;
                self.pending_byte = Some(tagged);
                return Ok(Some(tagged.stream));
            }
            if self.consume(tagged) {
                return Ok(Some(tagged.stream));
            }
        }
    }

    fn consume(&mut self, tagged: TaggedCommandByte) -> bool {
        let index = tagged.stream.index();
        let mut sink = RecordOrderSink {
            open: self.open[index],
            created: false,
        };
        self.decoders[index].append(&[tagged.byte], &mut sink);
        self.open[index] = sink.open;
        sink.created
    }
}

/// Reads final rewrite generations for one command stream.
pub struct StreamGenerationReader<'checkpoint, F>
where
    F: FnMut() -> bool,
{
    stream: Stream,
    bytes: CommandByteReader<'checkpoint, F>,
    decoder: Decoder,
    sink: StreamGenerationSink,
    finished: bool,
}

impl<'checkpoint, F> StreamGenerationReader<'checkpoint, F>
where
    F: FnMut() -> bool,
{
    /// Starts reading generations for one stream.
    pub fn new(stream: Stream, bytes: CommandByteReader<'checkpoint, F>) -> Self {
        Self {
            stream,
            bytes,
            decoder: Decoder::default(),
            sink: StreamGenerationSink::default(),
            finished: false,
        }
    }

    /// Returns the next completed record generation.
    pub async fn next_record(&mut self) -> Result<Option<RecordGeneration>, StoredResultReadError> {
        if self.finished {
            return Ok(None);
        }
        while let Some(tagged) = self.bytes.next().await? {
            if tagged.stream != self.stream {
                continue;
            }
            self.sink.terminated = false;
            self.decoder.append(&[tagged.byte], &mut self.sink);
            if self.sink.terminated {
                return Ok(Some(self.take_completed(true)));
            }
        }
        self.decoder.finish(&mut self.sink);
        self.finished = true;
        if !self.sink.open {
            return Ok(None);
        }
        Ok(Some(self.take_completed(false)))
    }

    fn take_completed(&mut self, terminated: bool) -> RecordGeneration {
        let generation = RecordGeneration {
            final_generation: self.sink.generation,
            valid: terminated || self.sink.visible,
        };
        self.sink = StreamGenerationSink::default();
        generation
    }
}

/// Replays one command stream at the final rewrite generation selected by the
/// independent generation pass.
pub struct StreamProjectionReader {
    stream: Stream,
    bytes: CommandByteReader<'static, fn() -> bool>,
    decoder: Decoder,
    open: bool,
    generation: usize,
    visible: bool,
    terminated: bool,
    finished: bool,
}

impl StreamProjectionReader {
    async fn open(
        capability: &mut SessionChildCapability,
        replay_store: Option<&dyn ReplaySpoolStore>,
        stored: &StoredResult,
        stream: Stream,
    ) -> Result<Self, StoredResultReadError> {
        Ok(Self {
            stream,
            bytes: CommandByteReader::open(capability, replay_store, stored, None).await?,
            decoder: Decoder::default(),
            open: false,
            generation: 0,
            visible: false,
            terminated: false,
            finished: false,
        })
    }

    async fn project_next<F>(
        &mut self,
        walker: &mut ProjectionRowWalker<'_, F>,
        styles: Styles<'_>,
        expected: RecordGeneration,
        should_emit: bool,
    ) -> Result<bool, StoredResultReadError>
    where
        F: FnMut() -> bool,
    {
        if self.finished {
            return Err(StoredResultReadError::CommandProjectionRecordMissing);
        }
        let target_generation = expected.final_generation;
        let emit = expected.valid && should_emit;
        let mut projector = PagedLiteralCommandRecord::new(walker, styles);
        while let Some(tagged) = self.bytes.next().await? {
            if tagged.stream != self.stream {
                continue;
            }
            if !self.open {
                self.open = true;
                self.generation = 0;
                self.visible = false;
            }
            self.terminated = false;
            let mut sink = StreamProjectionSink {
                open: &mut self.open,
                generation: &mut self.generation,
                visible: &mut self.visible,
                terminated: &mut self.terminated,
                target_generation,
                emit,
                projector: &mut projector,
                error: None,
                window_filled: false,
            };
            self.decoder.append(&[tagged.byte], &mut sink);
            if let Some(error) = sink.error {
                return Err(error);
            }
            if sink.window_filled {
                return Ok(false);
            }
            if self.terminated {
                return self.complete_record(projector, expected, emit, true);
            }
        }
        let mut sink = StreamProjectionSink {
            open: &mut self.open,
            generation: &mut self.generation,
            visible: &mut self.visible,
            terminated: &mut self.terminated,
            target_generation,
            emit,
            projector: &mut projector,
            error: None,
            window_filled: false,
        };
        self.decoder.finish(&mut sink);
        if let Some(error) = sink.error {
            return Err(error);
        }
        if sink.window_filled {
            return Ok(false);
        }
        self.finished = true;
        if !self.open {
            return Err(StoredResultReadError::CommandProjectionRecordMissing);
        }
        self.complete_record(projector, expected, emit, false)
    }

    fn complete_record<F>(
        &mut self,
        mut projector: PagedLiteralCommandRecord<'_, '_, '_, F>,
        expected: RecordGeneration,
        emit: bool,
        terminated: bool,
    ) -> Result<bool, StoredResultReadError>
    where
        F: FnMut() -> bool,
    {
        let valid = terminated || self.visible;
        if self.generation != expected.final_generation || valid != expected.valid {
            return Err(StoredResultReadError::CommandProjectionGenerationMismatch);
        }
        let keep_scanning = if emit {
            match projector.finish() {
                Ok(()) => true,
                Err(ProjectionError::WindowFilled) => false,
                Err(ProjectionError::InputPending(error)) => {
                    return Err(StoredResultReadError::InputPending(error));
                }
                Err(ProjectionError::PreparedWindowTooLarge) => {
                    return Err(StoredResultReadError::Projection(
                        ProjectionError::PreparedWindowTooLarge,
                    ));
                }
                Err(ProjectionError::InvalidViewport | ProjectionError::CommandProjectionOrdinalMismatch) => {
                    unreachable!("a command projector does not create viewports")
                }
            }
        } else {
            true
        };
        self.open = false;
        self.generation = 0;
        self.visible = false;
        self.terminated = false;
        Ok(keep_scanning)
    }
}

struct StreamProjectionSink<'a, 'walker, 'checkpoint, 'styles, F>
where
    F: FnMut() -> bool,
{
    open: &'a mut bool,
    generation: &'a mut usize,
    visible: &'a mut bool,
    terminated: &'a mut bool,
    target_generation: usize,
    emit: bool,
    projector: &'a mut PagedLiteralCommandRecord<'walker, 'checkpoint, 'styles, F>,
    error: Option<StoredResultReadError>,
    window_filled: bool,
}

impl<F> DecoderSink for StreamProjectionSink<'_, '_, '_, '_, F>
where
    F: FnMut() -> bool,
{
    fn append_text(&mut self, text: &str) {
        *self.open = true;
        *self.visible = true;
        if self.emit && *self.generation == self.target_generation {
            match self.projector.append(text.as_bytes()) {
                Ok(()) => {}
                Err(ProjectionError::WindowFilled) => self.window_filled = true,
                Err(ProjectionError::InputPending(error)) => {
                    self.error = Some(StoredResultReadError::InputPending(error));
                }
                Err(ProjectionError::PreparedWindowTooLarge) => {
                    self.error = Some(StoredResultReadError::Projection(
                        ProjectionError::PreparedWindowTooLarge,
                    ));
                }
                Err(ProjectionError::InvalidViewport | ProjectionError::CommandProjectionOrdinalMismatch) => {
                    unreachable!("a command projector does not create viewports")
                }
            }
        }
    }

    fn finish_line(&mut self) {
        *self.open = true;
        *self.terminated = true;
    }

    fn replace_line(&mut self) {
        *self.open = true;
        *self.generation += 1;
        *self.visible = false;
        self.projector.reset();
    }
}

/// Incrementally wraps a command record after it exceeds the exact rendering
/// budget, retaining only bounded row state.
pub struct PagedLiteralCommandRecord<'walker, 'checkpoint, 'styles, F>
where
    F: FnMut() -> bool,
{
    walker: &'walker mut ProjectionRowWalker<'checkpoint, F>,
    styles: Styles<'styles>,
    exact: Vec<u8>,
    streaming: bool,
    pending_row: Vec<u8>,
    pending_separator_spaces: usize,
    pending_valid: bool,
    row: Vec<u8>,
    row_width: usize,
    last_space_byte: Option<usize>,
    zero_width_run_bytes: usize,
    emitted_any: bool,
}

impl<'walker, 'checkpoint, 'styles, F> PagedLiteralCommandRecord<'walker, 'checkpoint, 'styles, F>
where
    F: FnMut() -> bool,
{
    /// Starts a record using the shared command-output styles and geometry.
    pub fn new(walker: &'walker mut ProjectionRowWalker<'checkpoint, F>, styles: Styles<'styles>) -> Self {
        Self {
            walker,
            styles,
            exact: Vec::new(),
            streaming: false,
            pending_row: Vec::new(),
            pending_separator_spaces: 0,
            pending_valid: false,
            row: Vec::new(),
            row_width: 0,
            last_space_byte: None,
            zero_width_run_bytes: 0,
            emitted_any: false,
        }
    }

    /// Appends another raw record fragment.
    pub fn append(&mut self, text: &[u8]) -> Result<(), ProjectionError> {
        if !self.streaming {
            if text.len() <= COMMAND_RECORD_EXACT_BYTES.saturating_sub(self.exact.len()) {
                self.exact.extend_from_slice(text);
                return Ok(());
            }
            self.streaming = true;
            let exact = std::mem::take(&mut self.exact);
            self.append_streaming(&exact)?;
        }
        self.append_streaming(text)
    }

    fn append_streaming(&mut self, text: &[u8]) -> Result<(), ProjectionError> {
        let mut cursor = ByteUnitCursor::new(text);
        let mut offset = 0;
        while offset < text.len() {
            let unit = cursor.unit_at(offset);
            let bytes = &text[offset..offset + unit.byte_len];
            if bytes == b"\t" {
                let absolute_column = self.gutter_width() + self.row_width + 1;
                let next = width::next_tab_stop_column(
                    width::Column::new(absolute_column.min(u16::MAX as usize) as u16).unwrap_or(width::Column::FIRST),
                    width::Column::new(self.walker.columns).unwrap_or(width::Column::FIRST),
                )
                .get() as usize;
                let spaces = next.saturating_sub(absolute_column);
                self.zero_width_run_bytes = 0;
                self.row.resize(self.row.len() + spaces, b' ');
                self.row_width += spaces;
            } else if bytes == b" " {
                self.append_space()?;
            } else if unit.cell_width == 0 {
                if self.zero_width_run_bytes.saturating_add(bytes.len()) > LITERAL_COMMAND_ZERO_WIDTH_ROW_BYTE_LIMIT {
                    self.emit_current_row(0)?;
                    self.zero_width_run_bytes = 0;
                }
                self.row.extend_from_slice(bytes);
                self.zero_width_run_bytes += bytes.len();
            } else {
                self.zero_width_run_bytes = 0;
                self.append_visible_unit(bytes, unit.cell_width)?;
            }
            offset += unit.byte_len;
        }
        Ok(())
    }

    /// Completes the record and emits its final row.
    pub fn finish(&mut self) -> Result<(), ProjectionError> {
        if !self.streaming {
            let rendered =
                render_command_output_record_with_primary_gutter(self.styles, &self.exact, self.walker.columns);
            if !self.walker.append(&rendered)? {
                return Err(ProjectionError::WindowFilled);
            }
            return Ok(());
        }
        let mut tail = Vec::new();
        if self.pending_valid {
            tail.extend_from_slice(&self.pending_row);
            tail.resize(tail.len() + self.pending_separator_spaces, b' ');
        }
        tail.extend_from_slice(&self.row);
        if tail.is_empty() && self.emitted_any {
            return Ok(());
        }
        let rendered = render_command_output_record_with_primary_gutter(self.styles, &tail, self.walker.columns);
        if !self.walker.append(&rendered)? {
            return Err(ProjectionError::WindowFilled);
        }
        Ok(())
    }

    /// Clears retained row state for the next logical record.
    pub fn reset(&mut self) {
        self.exact.clear();
        self.streaming = false;
        self.pending_row.clear();
        self.pending_separator_spaces = 0;
        self.pending_valid = false;
        self.row.clear();
        self.row_width = 0;
        self.last_space_byte = None;
        self.zero_width_run_bytes = 0;
        self.emitted_any = false;
    }

    fn append_visible_unit(&mut self, bytes: &[u8], unit_width: usize) -> Result<(), ProjectionError> {
        let content_columns = self.content_columns();
        let (display, display_width) = if unit_width > content_columns {
            (&b"?"[..], 1)
        } else {
            (bytes, unit_width)
        };
        while self.row_width + display_width > content_columns {
            if self.last_space_byte.is_some() {
                self.wrap_at_last_space()?;
            } else {
                self.emit_current_row(0)?;
            }
        }
        self.row.extend_from_slice(display);
        self.row_width += display_width;
        Ok(())
    }

    fn append_space(&mut self) -> Result<(), ProjectionError> {
        self.zero_width_run_bytes = 0;
        if self.row_width >= self.content_columns() {
            return self.emit_current_row(1);
        }
        let index = self.row.len();
        self.row.push(b' ');
        if index > 0 && self.row[index - 1] != b' ' {
            self.last_space_byte = Some(index);
        }
        self.row_width += 1;
        Ok(())
    }

    fn wrap_at_last_space(&mut self) -> Result<(), ProjectionError> {
        let break_index = self.last_space_byte.expect("checked by caller");
        let mut suffix_start = break_index;
        while self.row.get(suffix_start) == Some(&b' ') {
            suffix_start += 1;
        }
        let content = self.row[..break_index].to_vec();
        self.queue_row(&content, suffix_start - break_index)?;
        self.row.drain(..suffix_start);
        self.remeasure_row();
        Ok(())
    }

    fn emit_current_row(&mut self, separator_spaces: usize) -> Result<(), ProjectionError> {
        let content = std::mem::take(&mut self.row);
        self.queue_row(&content, separator_spaces)?;
        self.row_width = 0;
        self.last_space_byte = None;
        Ok(())
    }

    fn queue_row(&mut self, content: &[u8], separator_spaces: usize) -> Result<(), ProjectionError> {
        if self.pending_valid {
            self.emit_pending_row()?;
        }
        self.pending_row.clear();
        self.pending_row.extend_from_slice(content);
        self.pending_separator_spaces = separator_spaces;
        self.pending_valid = true;
        self.emitted_any = true;
        Ok(())
    }

    fn emit_pending_row(&mut self) -> Result<(), ProjectionError> {
        let mut output = Vec::new();
        if self.gutter_width() > 0 {
            output.extend_from_slice(self.styles.reset_style);
            output.extend_from_slice("│".as_bytes());
            output.extend_from_slice(self.styles.dim_style);
            output.push(b' ');
        } else {
            output.extend_from_slice(self.styles.dim_style);
        }
        output.extend_from_slice(&self.pending_row);
        output.extend_from_slice(self.styles.reset_style);
        output.push(b'\n');
        if !self.walker.append(&output)? {
            return Err(ProjectionError::WindowFilled);
        }
        self.pending_row.clear();
        self.pending_separator_spaces = 0;
        self.pending_valid = false;
        Ok(())
    }

    fn remeasure_row(&mut self) {
        self.row_width = visible_width_ignoring_ansi(&self.row);
        self.last_space_byte = self
            .row
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, byte)| (*byte == b' ' && index > 0 && self.row[index - 1] != b' ').then_some(index));
    }

    fn gutter_width(&self) -> usize {
        usize::from(self.walker.columns >= 3) * 2
    }

    fn content_columns(&self) -> usize {
        usize::from(self.walker.columns)
            .saturating_sub(self.gutter_width())
            .max(1)
    }
}

/// Pages terminal-safe bytes from one persisted result presentation range.
pub struct StoredResultSourceStream {
    reader: StoredResultReader,
    range: StoredResultRange,
    offset: usize,
    terminal_safe: TerminalSafeIndentedWriter,
}

impl StoredResultSourceStream {
    /// Opens a persisted result and locates its display body.
    pub async fn open(
        capability: &mut SessionChildCapability,
        replay_store: Option<&dyn ReplaySpoolStore>,
        stored: &StoredResult,
    ) -> Result<Self, StoredResultReadError> {
        let mut reader = open_stored_result_reader(capability, replay_store, stored).await?;
        let range = stored_result_reader_presentation_range(&mut reader).await?;
        Ok(Self::new(reader, range, &stored.line_prefix))
    }

    fn new(reader: StoredResultReader, range: StoredResultRange, prefix: &[u8]) -> Self {
        Self {
            reader,
            range,
            offset: range.start,
            terminal_safe: TerminalSafeIndentedWriter::new(prefix, b""),
        }
    }

    /// Whether unread display bytes remain.
    #[must_use]
    pub fn has_more(&self) -> bool {
        self.offset < self.range.end
    }

    /// Reads the next bounded raw page.
    pub async fn read_next_page(&mut self) -> Result<Vec<u8>, StoredResultReadError> {
        debug_assert!(self.has_more());
        let page = self
            .reader
            .read_page(self.offset, FULL_READ_CHUNK_BYTES.min(self.range.end - self.offset))
            .await?;
        if page.is_empty() {
            return Err(StoredResultReadError::UnexpectedEnd);
        }
        self.offset += page.len();
        Ok(page)
    }

    /// Terminal-safes one raw page into output.
    pub fn append_page(&mut self, output: &mut Vec<u8>, page: &[u8]) {
        self.terminal_safe.append(output, page);
    }

    /// Flushes a terminal-safe partial tail.
    pub fn append_tail(&mut self, output: &mut Vec<u8>) {
        self.terminal_safe.finish(output);
    }
}

async fn stored_result_reader_presentation_range(
    reader: &mut StoredResultReader,
) -> Result<StoredResultRange, StoredResultReadError> {
    if matches!(reader, StoredResultReader::CommandArtifact(_)) {
        return Ok(StoredResultRange {
            start: 0,
            end: reader.size(),
        });
    }
    if matches!(reader, StoredResultReader::CommandReplay { .. }) {
        return Err(StoredResultReadError::InvalidReplayPageRead);
    }
    let size = reader.size();
    let prefix = reader.read_page(0, FULL_READ_CHUNK_BYTES.min(size)).await?;
    let Some(start) = content_envelope_start(&prefix) else {
        return Ok(StoredResultRange { start: 0, end: size });
    };
    let suffix_len = size.min(b"</content>\n".len());
    let suffix_start = size - suffix_len;
    let suffix = reader.read_page(suffix_start, suffix_len).await?;
    if !suffix.ends_with(b"</content>") {
        return Ok(StoredResultRange { start: 0, end: size });
    }
    let mut suffix_end = suffix.len() - b"</content>".len();
    while suffix_end > 0 && matches!(suffix[suffix_end - 1], b'\n' | b'\r') {
        suffix_end -= 1;
    }
    let end = suffix_start + suffix_end;
    Ok(if end >= start {
        StoredResultRange { start, end }
    } else {
        StoredResultRange { start: 0, end: size }
    })
}

impl StoredResult {
    fn unavailable_placeholder() -> Self {
        Self {
            kind: StoredResultKind::ToolResult,
            handle: String::new(),
            preview: None,
            framed_bytes: 0,
            fallback_handle: None,
            fallback_artifact_handle: None,
            retained_command_fallback: None,
            retained_command_fallback_is_bounded_review: false,
            start_record: 0,
            end_record: None,
            unavailable: true,
            required_replay_unavailable: false,
            detail_depth: DetailDepth::Full,
            line_prefix: b"  ".to_vec(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Segment {
    Static(Vec<u8>),
    StoredResult(StoredResult),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ItemBoundary {
    entry_id: u32,
    segment_index: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ProjectionMeasurementPrefix {
    columns: u16,
    segment_count: usize,
    item_count: usize,
    checkpoint: ProjectionCheckpoint,
    anchor_row: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ProjectionStyles {
    system_notice_label_style: Vec<u8>,
    system_notice_text_style: Vec<u8>,
    reset_style: Vec<u8>,
    dim_style: Vec<u8>,
    red_style: Vec<u8>,
    cancelled_text_style: Vec<u8>,
    notice_information_style: Vec<u8>,
    notice_success_style: Vec<u8>,
    notice_warning_style: Vec<u8>,
    notice_error_style: Vec<u8>,
    notice_cancelled_style: Vec<u8>,
    diff_added_marker_style: Vec<u8>,
    diff_removed_marker_style: Vec<u8>,
    code_highlight_theme: CodeHighlightTheme,
}

impl Default for ProjectionStyles {
    fn default() -> Self {
        Self::from(Styles::default())
    }
}

impl From<Styles<'_>> for ProjectionStyles {
    fn from(styles: Styles<'_>) -> Self {
        Self {
            system_notice_label_style: styles.system_notice_label_style.to_vec(),
            system_notice_text_style: styles.system_notice_text_style.to_vec(),
            reset_style: styles.reset_style.to_vec(),
            dim_style: styles.dim_style.to_vec(),
            red_style: styles.red_style.to_vec(),
            cancelled_text_style: styles.cancelled_text_style.to_vec(),
            notice_information_style: styles.notice_information_style.to_vec(),
            notice_success_style: styles.notice_success_style.to_vec(),
            notice_warning_style: styles.notice_warning_style.to_vec(),
            notice_error_style: styles.notice_error_style.to_vec(),
            notice_cancelled_style: styles.notice_cancelled_style.to_vec(),
            diff_added_marker_style: styles.diff_added_marker_style.to_vec(),
            diff_removed_marker_style: styles.diff_removed_marker_style.to_vec(),
            code_highlight_theme: styles.code_highlight_theme,
        }
    }
}

impl ProjectionStyles {
    fn borrowed(&self) -> Styles<'_> {
        Styles {
            system_notice_label_style: &self.system_notice_label_style,
            system_notice_text_style: &self.system_notice_text_style,
            reset_style: &self.reset_style,
            dim_style: &self.dim_style,
            red_style: &self.red_style,
            cancelled_text_style: &self.cancelled_text_style,
            notice_information_style: &self.notice_information_style,
            notice_success_style: &self.notice_success_style,
            notice_warning_style: &self.notice_warning_style,
            notice_error_style: &self.notice_error_style,
            notice_cancelled_style: &self.notice_cancelled_style,
            diff_added_marker_style: &self.diff_added_marker_style,
            diff_removed_marker_style: &self.diff_removed_marker_style,
            code_highlight_theme: self.code_highlight_theme,
        }
    }
}

/// Retained segments and cache state for a width-rendered transcript document.
///
/// Static bytes are owned by the projection. Stored-result segments are
/// represented as boundaries in this slice; their descriptors and readers are
/// intentionally deferred with the rendering pipeline.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Projection {
    segments: Vec<Segment>,
    anchor_segment_index: Option<usize>,
    item_boundaries: Vec<ItemBoundary>,
    measured_item_rows: Vec<ProjectionItemRow>,
    measured_segment_checkpoints: Vec<ProjectionCheckpoint>,
    measurement_columns: Option<u16>,
    measured_total_rows: u32,
    measured_anchor_row: Option<u32>,
    measurement_prefix: Option<ProjectionMeasurementPrefix>,
    styles: ProjectionStyles,
}

impl Projection {
    /// Appends an owned static segment.
    pub fn push_static(&mut self, bytes: impl Into<Vec<u8>>) {
        self.segments.push(Segment::Static(bytes.into()));
        self.invalidate_measurement();
    }

    /// Appends a stored-result boundary.
    pub fn push_stored_result_boundary(&mut self) {
        self.segments
            .push(Segment::StoredResult(StoredResult::unavailable_placeholder()));
        self.invalidate_measurement();
    }

    /// Appends a persisted-result descriptor.
    pub fn push_stored_result(&mut self, stored: StoredResult) {
        self.segments.push(Segment::StoredResult(stored));
        self.invalidate_measurement();
    }

    /// Marks the next segment as the location of `entry_id`.
    pub fn mark_entry(&mut self, entry_id: u32) {
        self.item_boundaries.push(ItemBoundary {
            entry_id,
            segment_index: self.segments.len(),
        });
        self.invalidate_measurement();
    }

    /// Marks the next segment as the viewport anchor.
    pub fn mark_anchor(&mut self) {
        self.anchor_segment_index = Some(self.segments.len());
        self.invalidate_measurement();
    }

    /// Installs one completed measurement.
    ///
    /// This is the seam the later row walker will use to populate the cache.
    pub fn record_measurement(
        &mut self,
        columns: u16,
        total_rows: u32,
        anchor_row: Option<u32>,
        item_rows: Vec<ProjectionItemRow>,
        segment_checkpoints: Vec<ProjectionCheckpoint>,
    ) {
        self.measurement_columns = Some(columns);
        self.measured_total_rows = total_rows;
        self.measured_anchor_row = anchor_row;
        self.measured_item_rows = item_rows;
        self.measured_segment_checkpoints = segment_checkpoints;
        self.measurement_prefix = None;
    }

    /// Returns the cached measurement at `columns`.
    #[must_use]
    pub fn measurement(&self, columns: u16) -> Option<ProjectionMeasurement> {
        (self.measurement_columns == Some(columns)).then(|| ProjectionMeasurement {
            total_rows: self.measured_total_rows,
            anchor_row: self.measured_anchor_row,
            item_rows: self.measured_item_rows.clone(),
        })
    }

    /// Clears geometry that no longer describes the projection.
    pub fn invalidate_measurement(&mut self) {
        self.measurement_columns = None;
        self.measured_total_rows = 0;
        self.measured_anchor_row = None;
        self.measurement_prefix = None;
    }

    fn reusable_measurement_prefix(
        &self,
        first_item: usize,
        first_segment: usize,
    ) -> Option<ProjectionMeasurementPrefix> {
        if let Some(columns) = self.measurement_columns
            && self.measured_item_rows.len() == self.item_boundaries.len()
            && self.measured_segment_checkpoints.len() == self.segments.len()
            && first_segment < self.measured_segment_checkpoints.len()
        {
            return Some(ProjectionMeasurementPrefix {
                columns,
                segment_count: first_segment,
                item_count: first_item,
                checkpoint: self.measured_segment_checkpoints[first_segment],
                anchor_row: self
                    .anchor_segment_index
                    .filter(|anchor| *anchor < first_segment)
                    .and(self.measured_anchor_row),
            });
        }

        self.measurement_prefix
            .filter(|prefix| first_segment >= prefix.segment_count && first_item >= prefix.item_count)
    }

    /// Chooses the latest measured segment that starts on a clean row no later
    /// than `start_row`.
    #[must_use]
    pub fn window_start(&self, columns: u16, start_row: u32) -> ProjectionWindowStart {
        let origin = ProjectionWindowStart::default();
        if self.measurement_columns != Some(columns) || self.measured_segment_checkpoints.len() != self.segments.len() {
            return origin;
        }

        let mut selected = origin;
        for (segment_index, checkpoint) in self.measured_segment_checkpoints.iter().copied().enumerate() {
            if checkpoint.row > start_row {
                break;
            }
            let starts_inside_visible_row =
                checkpoint.row == start_row && (checkpoint.row_has_bytes || checkpoint.column != 1);
            if starts_inside_visible_row {
                continue;
            }
            selected = ProjectionWindowStart {
                segment_index,
                checkpoint,
            };
        }
        selected
    }

    fn boundary_index_for_entry(&self, entry_id: u32) -> Option<usize> {
        self.item_boundaries
            .iter()
            .rposition(|boundary| boundary.entry_id == entry_id)
    }

    fn boundary_has_content(&self, index: usize) -> bool {
        let start = self.item_boundaries[index].segment_index;
        let end = self
            .item_boundaries
            .get(index + 1)
            .map_or(self.segments.len(), |boundary| boundary.segment_index);

        self.segments[start..end].iter().any(|segment| match segment {
            Segment::StoredResult(_) => true,
            Segment::Static(bytes) => bytes.iter().any(|byte| !matches!(byte, b'\r' | b'\n')),
        })
    }

    /// Returns the entry whose retained content supplies context at
    /// `entry_id`.
    ///
    /// An empty entry at a shared segment boundary belongs to the nearest
    /// preceding entry with a lower segment index.
    #[must_use]
    pub fn retained_context_entry_id(&self, entry_id: u32) -> Option<u32> {
        let index = self.boundary_index_for_entry(entry_id)?;
        if self.boundary_has_content(index) {
            return Some(entry_id);
        }
        let segment_index = self.item_boundaries[index].segment_index;
        let first_at_segment = self
            .item_boundaries
            .partition_point(|boundary| boundary.segment_index < segment_index);
        first_at_segment
            .checked_sub(1)
            .map(|prior| self.item_boundaries[prior].entry_id)
    }

    /// Replaces the projection from the last boundary for `entry_id`.
    ///
    /// Returns `false` without changing either projection when the entry is not
    /// present. On success, suffix segments and boundaries are moved into
    /// `self`, and any reusable measurement prefix is retained.
    pub fn replace_from_entry(&mut self, entry_id: u32, suffix: &mut Self) -> bool {
        let Some(first_item) = self.boundary_index_for_entry(entry_id) else {
            return false;
        };
        let first_segment = self.item_boundaries[first_item].segment_index;
        let measurement_prefix = self.reusable_measurement_prefix(first_item, first_segment);

        self.segments.truncate(first_segment);
        self.segments.append(&mut suffix.segments);

        self.item_boundaries.truncate(first_item);
        self.item_boundaries
            .extend(suffix.item_boundaries.drain(..).map(|boundary| ItemBoundary {
                entry_id: boundary.entry_id,
                segment_index: first_segment + boundary.segment_index,
            }));

        self.anchor_segment_index = suffix
            .anchor_segment_index
            .map(|index| first_segment + index)
            .or_else(|| self.anchor_segment_index.filter(|index| *index < first_segment));
        self.invalidate_measurement();
        self.measurement_prefix = measurement_prefix;
        true
    }
}

/// Owns static output while a projection is composed and turns each boundary
/// into an owned segment.
#[derive(Debug)]
pub struct ProjectionBuilder {
    projection: Projection,
    projection_columns: u16,
    output: Vec<u8>,
}

impl ProjectionBuilder {
    /// Starts an empty projection at one terminal width.
    #[must_use]
    pub fn new(styles: Styles<'_>, projection_columns: u16) -> Self {
        Self {
            projection: Projection {
                styles: ProjectionStyles::from(styles),
                ..Projection::default()
            },
            projection_columns,
            output: Vec::new(),
        }
    }

    /// Width used to compose the projection.
    #[must_use]
    pub const fn columns(&self) -> u16 {
        self.projection_columns
    }

    /// Static output currently being composed.
    pub fn static_output(&mut self) -> &mut Vec<u8> {
        &mut self.output
    }

    /// Styles retained by the projection.
    #[must_use]
    pub fn styles(&self) -> Styles<'_> {
        self.projection.styles.borrowed()
    }

    /// Marks the current segment boundary as the viewport anchor.
    pub fn mark_anchor(&mut self) {
        self.flush_static();
        self.projection.anchor_segment_index = Some(self.projection.segments.len());
    }

    /// Marks the current segment boundary as one transcript entry.
    pub fn mark_entry(&mut self, entry_id: u32) {
        self.flush_static();
        self.projection.item_boundaries.push(ItemBoundary {
            entry_id,
            segment_index: self.projection.segments.len(),
        });
    }

    /// Appends a persisted-result segment after flushing static output.
    pub fn append_stored_result(&mut self, stored: StoredResult) {
        self.flush_static();
        self.projection.segments.push(Segment::StoredResult(stored));
    }

    /// Finishes the projection and transfers all buffered output into it.
    #[must_use]
    pub fn finish(mut self) -> Projection {
        self.flush_static();
        self.projection
            .measured_item_rows
            .reserve(self.projection.item_boundaries.len());
        self.projection
            .measured_segment_checkpoints
            .reserve(self.projection.segments.len());
        self.projection
    }

    fn flush_static(&mut self) {
        if self.output.is_empty() {
            return;
        }
        self.projection
            .segments
            .push(Segment::Static(std::mem::take(&mut self.output)));
    }
}

/// Returns the strongest persisted source attached to a tool detail.
#[must_use]
pub fn stored_result_for_detail(detail: &ToolDetailRecord) -> Option<StoredResult> {
    if let Some(replay) = &detail.command_output_replay {
        match replay {
            CommandOutputReplay::Available(descriptor) => {
                return Some(StoredResult {
                    kind: StoredResultKind::CommandReplay,
                    handle: descriptor.handle.clone(),
                    preview: detail.result.clone(),
                    framed_bytes: descriptor.framed_bytes,
                    fallback_handle: detail.result_handle.clone(),
                    fallback_artifact_handle: detail.command_artifact_handle.clone(),
                    retained_command_fallback: None,
                    retained_command_fallback_is_bounded_review: false,
                    start_record: 0,
                    end_record: None,
                    unavailable: false,
                    required_replay_unavailable: false,
                    detail_depth: DetailDepth::Full,
                    line_prefix: b"  ".to_vec(),
                });
            }
            CommandOutputReplay::Unavailable => {
                if let Some(handle) = &detail.command_artifact_handle {
                    let mut stored = StoredResult::unavailable_placeholder();
                    stored.kind = StoredResultKind::CommandArtifact;
                    stored.handle.clone_from(handle);
                    stored.preview = detail.result.clone();
                    stored.fallback_handle = detail.result_handle.clone();
                    stored.unavailable = false;
                    stored.required_replay_unavailable = true;
                    return Some(stored);
                }
                if let Some(handle) = &detail.result_handle {
                    let mut stored = StoredResult::unavailable_placeholder();
                    stored.kind = StoredResultKind::CommandResult;
                    stored.handle.clone_from(handle);
                    stored.preview = detail.result.clone();
                    stored.unavailable = false;
                    stored.required_replay_unavailable = true;
                    return Some(stored);
                }
                let mut stored = StoredResult::unavailable_placeholder();
                stored.kind = StoredResultKind::CommandReplay;
                stored.preview = detail.result.clone();
                stored.required_replay_unavailable = true;
                return Some(stored);
            }
        }
    }
    if let Some(handle) = &detail.command_artifact_handle {
        let mut stored = StoredResult::unavailable_placeholder();
        stored.kind = StoredResultKind::CommandArtifact;
        stored.handle.clone_from(handle);
        stored.preview = detail.result.clone();
        stored.fallback_handle = detail.result_handle.clone();
        stored.unavailable = false;
        return Some(stored);
    }
    detail.result_handle.as_ref().map(|handle| {
        let mut stored = StoredResult::unavailable_placeholder();
        stored.kind = if detail.is_captured_command() {
            StoredResultKind::CommandResult
        } else {
            StoredResultKind::ToolResult
        };
        stored.handle.clone_from(handle);
        stored.preview = detail.result.clone();
        stored.unavailable = false;
        stored
    })
}

/// Returns the persisted source preferred by bounded review presentation.
#[must_use]
pub fn review_stored_result_for_detail(detail: &ToolDetailRecord) -> Option<StoredResult> {
    if let Some(handle) = &detail.command_artifact_handle {
        let mut stored = StoredResult::unavailable_placeholder();
        stored.kind = StoredResultKind::CommandArtifact;
        stored.handle.clone_from(handle);
        stored.preview = detail.result.clone();
        stored.fallback_handle = detail.result_handle.clone();
        stored.unavailable = false;
        return Some(stored);
    }
    if let Some(handle) = &detail.result_handle {
        let mut stored = StoredResult::unavailable_placeholder();
        stored.kind = if detail.is_captured_command() {
            StoredResultKind::CommandResult
        } else {
            StoredResultKind::ToolResult
        };
        stored.handle.clone_from(handle);
        stored.preview = detail.result.clone();
        stored.unavailable = false;
        return Some(stored);
    }
    stored_result_for_detail(detail)
}

/// Outcome of degrading one persisted-result source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoredResultDegradation {
    /// Another persisted source should be tried.
    Retry,
    /// No persisted source remains.
    Unavailable,
}

/// Activates the next fallback in the replay → artifact → result chain.
pub fn activate_stored_result_fallback(stored: &mut StoredResult) -> bool {
    if stored.kind == StoredResultKind::CommandReplay {
        stored.required_replay_unavailable = true;
        if let Some(handle) = stored.fallback_artifact_handle.take() {
            stored.kind = StoredResultKind::CommandArtifact;
            stored.handle = handle;
            return true;
        }
        if let Some(handle) = stored.fallback_handle.take() {
            stored.kind = StoredResultKind::CommandResult;
            stored.handle = handle;
            return true;
        }
        return false;
    }
    if stored.kind != StoredResultKind::CommandArtifact {
        return false;
    }
    let Some(handle) = stored.fallback_handle.take() else {
        return false;
    };
    stored.kind = StoredResultKind::CommandResult;
    stored.handle = handle;
    true
}

/// Advances a persisted result to its next source or marks it unavailable.
pub fn degrade_stored_result(stored: &mut StoredResult) -> StoredResultDegradation {
    if activate_stored_result_fallback(stored) {
        StoredResultDegradation::Retry
    } else {
        stored.unavailable = true;
        StoredResultDegradation::Unavailable
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SourceEntryAssociation {
    detail_index: Option<usize>,
    command_block_index: Option<usize>,
    command_source_owned: bool,
}

/// Indexes direct and lifecycle-based associations used while composing a
/// projection.
#[derive(Debug)]
pub struct ProjectionSourceIndex<'source> {
    details: &'source [ToolDetailRecord],
    command_blocks: &'source [CommandOutputBlock],
    by_entry: HashMap<u32, SourceEntryAssociation>,
    command_by_lifecycle: HashMap<ToolLifecycleId, usize>,
    detail_by_command_block: Vec<Option<usize>>,
}

impl<'source> ProjectionSourceIndex<'source> {
    /// Builds an index without interruption.
    #[must_use]
    pub fn build(details: &'source [ToolDetailRecord], command_blocks: &'source [CommandOutputBlock]) -> Self {
        Self::build_interruptible::<fn() -> bool>(details, command_blocks, None)
            .expect("no checkpoint can report pending input")
    }

    /// Builds an index while polling pending input at bounded checkpoints.
    pub fn build_interruptible<F>(
        details: &'source [ToolDetailRecord],
        command_blocks: &'source [CommandOutputBlock],
        mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Self, BuildCheckpointError>
    where
        F: FnMut() -> bool,
    {
        let mut index = Self {
            details,
            command_blocks,
            by_entry: HashMap::new(),
            command_by_lifecycle: HashMap::new(),
            detail_by_command_block: vec![None; command_blocks.len()],
        };
        for (block_index, block) in command_blocks.iter().enumerate() {
            build_checkpoint::tick(checkpoint.as_deref_mut())?;
            if let Some(lifecycle_id) = &block.lifecycle_id {
                index
                    .command_by_lifecycle
                    .entry(lifecycle_id.clone())
                    .or_insert(block_index);
            }
            if let Some(entry_id) = block.entry_id {
                index.add_command_entry(entry_id, block_index);
            }
            for range in &block.pruned_ranges {
                build_checkpoint::tick(checkpoint.as_deref_mut())?;
                index.add_command_entry(range.anchor_entry_id, block_index);
            }
            for &entry_id in block.live_entry_ids.iter().chain(&block.source_entry_ids) {
                build_checkpoint::tick(checkpoint.as_deref_mut())?;
                index.add_command_entry(entry_id, block_index);
            }
        }

        for (detail_index, detail) in details.iter().enumerate() {
            build_checkpoint::tick(checkpoint.as_deref_mut())?;
            index
                .entry_association(detail.entry_id)
                .detail_index
                .get_or_insert(detail_index);
            let block_index = index.command_block_index_for_detail(detail);
            if let Some(value) = block_index
                && index.detail_by_command_block[value].is_none()
            {
                index.detail_by_command_block[value] = Some(detail_index);
            }
            let has_stored_result = stored_result_for_detail(detail).is_some();
            if let Some(entry_id) = detail.command_output_entry_id {
                let output_block = index.command_block_index_for_entry(entry_id);
                if output_block.is_none()
                    || command_source_is_owned(
                        detail,
                        &command_blocks[output_block.expect("checked as present")],
                        has_stored_result,
                    )
                {
                    index.mark_command_source_owned(entry_id);
                }
            }
            if let Some(value) = block_index {
                let block = &command_blocks[value];
                if !command_source_is_owned(detail, block, has_stored_result) {
                    continue;
                }
                for &entry_id in block.source_entry_ids.iter().chain(&block.live_entry_ids) {
                    build_checkpoint::tick(checkpoint.as_deref_mut())?;
                    index.mark_command_source_owned(entry_id);
                }
            }
        }
        Ok(index)
    }

    fn entry_association(&mut self, entry_id: u32) -> &mut SourceEntryAssociation {
        self.by_entry.entry(entry_id).or_default()
    }

    fn add_command_entry(&mut self, entry_id: u32, block_index: usize) {
        self.entry_association(entry_id)
            .command_block_index
            .get_or_insert(block_index);
    }

    fn mark_command_source_owned(&mut self, entry_id: u32) {
        self.entry_association(entry_id).command_source_owned = true;
    }

    /// Finds retained tool detail by transcript entry.
    #[must_use]
    pub fn detail_for_entry(&self, entry_id: u32) -> Option<&'source ToolDetailRecord> {
        let index = self.by_entry.get(&entry_id)?.detail_index?;
        self.details.get(index)
    }

    /// Finds a command block directly associated with an entry.
    #[must_use]
    pub fn command_block_index_for_entry(&self, entry_id: u32) -> Option<usize> {
        self.by_entry.get(&entry_id)?.command_block_index
    }

    /// Finds a reconstructable command block associated with an entry.
    #[must_use]
    pub fn renderable_command_block_index_for_entry(&self, entry_id: u32) -> Option<usize> {
        let index = self.command_block_index_for_entry(entry_id)?;
        let block = &self.command_blocks[index];
        (block.can_reconstruct_entries() || block.retention_overflow).then_some(index)
    }

    /// Finds a command block by lifecycle identity.
    #[must_use]
    pub fn command_block_index_for_lifecycle(&self, lifecycle_id: &ToolLifecycleId) -> Option<usize> {
        self.command_by_lifecycle.get(lifecycle_id).copied()
    }

    /// Finds the command block belonging to a detail record.
    #[must_use]
    pub fn command_block_index_for_detail(&self, detail: &ToolDetailRecord) -> Option<usize> {
        detail
            .command_output_entry_id
            .and_then(|entry_id| self.command_block_index_for_entry(entry_id))
            .or_else(|| {
                detail
                    .lifecycle_id
                    .as_ref()
                    .and_then(|id| self.command_block_index_for_lifecycle(id))
            })
    }

    /// Finds the first detail associated with a command block.
    #[must_use]
    pub fn detail_for_command_block(&self, block_index: usize) -> Option<&'source ToolDetailRecord> {
        let detail_index = self.detail_by_command_block.get(block_index).copied().flatten()?;
        self.details.get(detail_index)
    }

    /// Whether an entry's compact command source is replaced by projection
    /// content.
    #[must_use]
    pub fn command_source_owned(&self, entry_id: u32) -> bool {
        self.by_entry
            .get(&entry_id)
            .is_some_and(|association| association.command_source_owned)
    }
}

fn is_active_partial_command(detail: &ToolDetailRecord, block: &CommandOutputBlock) -> bool {
    detail.is_captured_command()
        && detail.outcome.is_none()
        && stored_result_for_detail(detail).is_none()
        && block.retention_overflow
}

fn command_source_is_owned(detail: &ToolDetailRecord, block: &CommandOutputBlock, has_stored_result: bool) -> bool {
    block.can_reconstruct_entries() || has_stored_result || is_active_partial_command(detail, block)
}

/// Resolves the transcript entry associated with a retained command line.
#[must_use]
pub fn command_line_entry_id(block: &CommandOutputBlock, line_index: usize) -> Option<u32> {
    let line = &block.lines[line_index];
    line.entry_id
        .or_else(|| block.source_entry_ids.get(line_index).copied())
        .or_else(|| block.live_entry_ids.get(line_index).copied())
        .or(block.entry_id)
}

/// Resolves a command line's absolute record ordinal, including legacy blocks
/// whose lines all carry the default zero.
#[must_use]
pub fn command_line_record_ordinal(block: &CommandOutputBlock, line_index: usize) -> usize {
    let ordinal = block.lines[line_index].record_ordinal;
    if line_index > 0 && ordinal == 0 {
        line_index
    } else {
        ordinal
    }
}

/// Finds the latest transcript entry at which deferred command output belongs.
#[must_use]
pub fn command_deferred_anchor_entry_id(block: &CommandOutputBlock) -> Option<u32> {
    let mut best: Option<(usize, u32)> = None;
    for line_index in 0..block.lines.len() {
        let Some(entry_id) = command_line_entry_id(block, line_index) else {
            continue;
        };
        let record_end = command_line_record_ordinal(block, line_index).saturating_add(1);
        if best.is_none_or(|(best_end, _)| record_end >= best_end) {
            best = Some((record_end, entry_id));
        }
    }
    for range in &block.pruned_ranges {
        if best.is_none_or(|(best_end, _)| range.end_record >= best_end) {
            best = Some((range.end_record, range.anchor_entry_id));
        }
    }
    best.map(|(_, entry_id)| entry_id)
        .or_else(|| block.source_entry_ids.last().copied())
        .or_else(|| block.live_entry_ids.last().copied())
        .or(block.entry_id)
}

/// Number of retained command records known to be stable.
#[must_use]
pub fn stable_command_record_count(block: &CommandOutputBlock) -> usize {
    if block.retention_overflow {
        block
            .overflow_line_index
            .unwrap_or(block.lines.len())
            .min(block.lines.len())
    } else {
        block.lines.len()
    }
}

/// Finds a pruned interval containing an absolute command record.
#[must_use]
pub fn pruned_range_covering_record(
    block: &CommandOutputBlock,
    record_ordinal: usize,
) -> Option<CommandOutputPrunedRange> {
    block
        .pruned_ranges
        .iter()
        .copied()
        .find(|range| record_ordinal >= range.start_record && record_ordinal < range.end_record)
}

/// Finds the next pruned interval strictly inside a record range.
#[must_use]
pub fn next_pruned_range_start(block: &CommandOutputBlock, start_record: usize, end_record: usize) -> Option<usize> {
    block
        .pruned_ranges
        .iter()
        .filter_map(|range| {
            (range.start_record > start_record && range.start_record < end_record).then_some(range.start_record)
        })
        .min()
}

/// Exclusive end of all retained and explicitly pruned command records.
#[must_use]
pub fn represented_command_record_end(block: &CommandOutputBlock, stable_count: usize) -> usize {
    let retained_end = (0..stable_count)
        .map(|index| command_line_record_ordinal(block, index).saturating_add(1))
        .max()
        .unwrap_or(0);
    block
        .pruned_ranges
        .iter()
        .fold(retained_end, |end, range| end.max(range.end_record))
}

/// Whether the transcript contains `entry_id`.
#[must_use]
pub fn transcript_has_entry(entries: &[TranscriptEntry], entry_id: u32) -> bool {
    entries.iter().any(|entry| entry.id() == entry_id)
}

/// Appends every visible retained command record.
pub fn append_command_block(
    output: &mut Vec<u8>,
    block: &CommandOutputBlock,
    styles: Styles<'_>,
    columns: u16,
) -> bool {
    let mut ends_with_newline = false;
    for line in &block.lines {
        if !line.visible {
            continue;
        }
        let rendered = render_command_output_record_with_primary_gutter(styles, &line.text, columns);
        ends_with_newline = rendered.ends_with(b"\n");
        output.extend_from_slice(&rendered);
    }
    ends_with_newline
}

/// Appends the stable prefix of an active command followed by its availability
/// marker.
pub fn append_stable_active_command_prefix(
    output: &mut Vec<u8>,
    block: &CommandOutputBlock,
    styles: Styles<'_>,
    columns: u16,
) {
    let stable_end = block
        .overflow_line_index
        .unwrap_or(block.lines.len())
        .min(block.lines.len());
    for line in &block.lines[..stable_end] {
        if !line.visible {
            continue;
        }
        output.extend_from_slice(&render_command_output_record_with_primary_gutter(
            styles, &line.text, columns,
        ));
    }
    write_secondary_rail_line(
        output,
        styles,
        b" \xe2\x80\xa6 full output available when command finishes",
    );
}

/// Appends raw retained command entries in transcript order.
pub fn append_retained_command_entries(
    output: &mut Vec<u8>,
    entries: &[TranscriptEntry],
    block: &CommandOutputBlock,
) -> bool {
    let mut ends_with_newline = false;
    for entry in entries {
        let TranscriptEntry::RawBytes { id, bytes, .. } = entry else {
            continue;
        };
        if !command_block_owns_entry(block, *id) {
            continue;
        }
        output.extend_from_slice(bytes);
        ends_with_newline = bytes.ends_with(b"\n");
    }
    ends_with_newline
}

/// Appends a command process exit or signal as a guttered record.
pub fn append_command_process_presentation(
    output: &mut Vec<u8>,
    styles: Styles<'_>,
    presentation: CommandProcessOutcome,
    columns: u16,
) {
    let text = match presentation {
        CommandProcessOutcome::Exited { code } => format!("exit code {code}"),
        CommandProcessOutcome::Signaled { signal } => format!("signal {signal}"),
        CommandProcessOutcome::TimedOut => "timed out".to_owned(),
        CommandProcessOutcome::OutputCaptureFailed => "output capture failed".to_owned(),
    };
    let rendered = render_command_output_record_with_primary_gutter(styles, text.as_bytes(), columns);
    output.extend_from_slice(&rendered);
    if !rendered.ends_with(b"\n") {
        output.push(b'\n');
    }
}

/// Parses and appends all records from an inline foreground command result.
pub fn append_inline_command_result(output: &mut Vec<u8>, styles: Styles<'_>, result: &str, columns: u16) -> bool {
    append_inline_command_result_range(output, styles, result, columns, 0, usize::MAX)
}

/// Parses and appends an absolute record range from an inline foreground
/// command result.
pub fn append_inline_command_result_range(
    output: &mut Vec<u8>,
    styles: Styles<'_>,
    result: &str,
    columns: u16,
    start_record: usize,
    requested_end_record: usize,
) -> bool {
    let Some(parsed) = canonicalize_foreground_result(result) else {
        return false;
    };
    let records = parsed.records();
    if requested_end_record != usize::MAX && requested_end_record > records.len() {
        return false;
    }
    let end_record = requested_end_record.min(records.len());
    if start_record > end_record {
        return false;
    }
    for record in &records[start_record..end_record] {
        let rendered = render_command_output_record_with_primary_gutter(styles, record.text.as_bytes(), columns);
        output.extend_from_slice(&rendered);
        if !rendered.ends_with(b"\n") {
            output.push(b'\n');
        }
    }
    true
}

/// Appends the permanent command-output loss marker.
pub fn append_permanent_command_unavailable(output: &mut Vec<u8>, styles: Styles<'_>) {
    write_secondary_rail_line(output, styles, b" \xe2\x80\xa6 full output unavailable");
}

#[derive(Clone, Copy)]
struct ByteDisplayUnit {
    byte_len: usize,
    cell_width: usize,
}

struct ByteUnitCursor<'a> {
    bytes: &'a [u8],
    valid_start: usize,
    valid_text: &'a str,
}

impl<'a> ByteUnitCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            valid_start: 0,
            valid_text: "",
        }
    }

    fn unit_at(&mut self, index: usize) -> ByteDisplayUnit {
        if index >= self.bytes.len() {
            return ByteDisplayUnit {
                byte_len: 0,
                cell_width: 0,
            };
        }
        if index >= self.valid_start && index < self.valid_start + self.valid_text.len() {
            return self.unit_in_valid_run(index);
        }

        let suffix = &self.bytes[index..];
        let valid_len = std::str::from_utf8(suffix).map_or_else(|error| error.valid_up_to(), str::len);
        if valid_len == 0 {
            self.valid_start = index;
            self.valid_text = "";
            return ByteDisplayUnit {
                byte_len: 1,
                cell_width: 1,
            };
        }
        self.valid_start = index;
        self.valid_text =
            std::str::from_utf8(&suffix[..valid_len]).expect("the prefix before a UTF-8 error is valid UTF-8");
        self.unit_in_valid_run(index)
    }

    fn unit_in_valid_run(&self, index: usize) -> ByteDisplayUnit {
        let unit = width::display_unit_at(self.valid_text, index - self.valid_start);
        ByteDisplayUnit {
            byte_len: unit.byte_len(),
            cell_width: unit.cell_width(),
        }
    }
}

fn visible_width_ignoring_ansi(bytes: &[u8]) -> usize {
    let mut units = ByteUnitCursor::new(bytes);
    let mut total = 0_usize;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == 0x1b {
            index = ansi_sequence_end(bytes, index);
            continue;
        }
        let unit = units.unit_at(index);
        if unit.byte_len == 0 {
            break;
        }
        total = total.saturating_add(unit.cell_width);
        index += unit.byte_len;
    }
    total
}

struct ProjectionWindow {
    output: Vec<u8>,
    start_row: u32,
    end_row: u32,
}

/// Measures projection bytes or extracts a width-aware viewport window.
pub struct ProjectionRowWalker<'checkpoint, F> {
    columns: u16,
    row: u32,
    column: u16,
    row_has_bytes: bool,
    window: Option<ProjectionWindow>,
    build_checkpoint: Option<&'checkpoint mut BuildCheckpoint<F>>,
    max_output_bytes: usize,
}

impl<'checkpoint, F> ProjectionRowWalker<'checkpoint, F>
where
    F: FnMut() -> bool,
{
    fn init_measure(columns: u16, build_checkpoint: Option<&'checkpoint mut BuildCheckpoint<F>>) -> Self {
        Self {
            columns: columns.max(1),
            row: 0,
            column: 1,
            row_has_bytes: false,
            window: None,
            build_checkpoint,
            max_output_bytes: usize::MAX,
        }
    }

    fn init_measure_at(
        columns: u16,
        start: ProjectionCheckpoint,
        build_checkpoint: Option<&'checkpoint mut BuildCheckpoint<F>>,
    ) -> Self {
        Self {
            columns: columns.max(1),
            row: start.row,
            column: start.column,
            row_has_bytes: start.row_has_bytes,
            window: None,
            build_checkpoint,
            max_output_bytes: usize::MAX,
        }
    }

    fn init_window(
        columns: u16,
        start_row: u32,
        visible_rows: u16,
        build_checkpoint: Option<&'checkpoint mut BuildCheckpoint<F>>,
    ) -> Self {
        Self::init_window_at(
            columns,
            start_row,
            visible_rows,
            ProjectionCheckpoint::default(),
            build_checkpoint,
        )
    }

    fn init_window_at(
        columns: u16,
        start_row: u32,
        visible_rows: u16,
        start: ProjectionCheckpoint,
        build_checkpoint: Option<&'checkpoint mut BuildCheckpoint<F>>,
    ) -> Self {
        Self {
            columns: columns.max(1),
            row: start.row,
            column: start.column,
            row_has_bytes: start.row_has_bytes,
            window: Some(ProjectionWindow {
                output: Vec::new(),
                start_row,
                end_row: start_row.saturating_add(u32::from(visible_rows)),
            }),
            build_checkpoint,
            max_output_bytes: usize::MAX,
        }
    }

    fn checkpoint(&self) -> ProjectionCheckpoint {
        ProjectionCheckpoint {
            row: self.row,
            column: self.column,
            row_has_bytes: self.row_has_bytes,
        }
    }

    fn total_rows(&self) -> u32 {
        self.row.saturating_add(u32::from(self.row_has_bytes))
    }

    fn window_filled(&self) -> bool {
        self.window.as_ref().is_some_and(|window| self.row >= window.end_row)
    }

    fn emit(&mut self, bytes: &[u8]) -> Result<(), ProjectionError> {
        if let Some(window) = self.window.as_mut()
            && self.row >= window.start_row
        {
            let written = window.output.len();
            if bytes.len() > self.max_output_bytes.saturating_sub(written) {
                return Err(ProjectionError::PreparedWindowTooLarge);
            }
            window.output.extend_from_slice(bytes);
        }
        Ok(())
    }

    fn append(&mut self, bytes: &[u8]) -> Result<bool, ProjectionError> {
        self.append_with_soft_wrap_prefix(bytes, b"")
    }

    fn append_with_soft_wrap_prefix(&mut self, bytes: &[u8], soft_wrap_prefix: &[u8]) -> Result<bool, ProjectionError> {
        let mut units = ByteUnitCursor::new(bytes);
        let mut index = 0;
        while index < bytes.len() {
            build_checkpoint::tick(self.build_checkpoint.as_deref_mut())?;
            if self.window_filled() {
                return Ok(false);
            }
            let byte = bytes[index];
            if byte == 0x1b {
                let end = ansi_sequence_end(bytes, index);
                self.emit(&bytes[index..end])?;
                self.row_has_bytes = true;
                index = end;
                continue;
            }
            if byte == b'\n' {
                self.emit(&bytes[index..index + 1])?;
                self.row = self.row.saturating_add(1);
                self.column = 1;
                self.row_has_bytes = false;
                index += 1;
                continue;
            }
            if byte == b'\r' {
                self.emit(&bytes[index..index + 1])?;
                self.column = 1;
                self.row_has_bytes = true;
                index += 1;
                continue;
            }
            if byte == b'\t' {
                self.emit(&bytes[index..index + 1])?;
                let zero_based = u32::from(self.column) - 1;
                let next = (zero_based / 8 + 1) * 8 + 1;
                self.column =
                    u16::try_from(next.min(u32::from(self.columns))).expect("a column clamped to u16 remains u16");
                self.row_has_bytes = true;
                index += 1;
                continue;
            }
            if byte < 32 {
                self.emit(&bytes[index..index + 1])?;
                self.row_has_bytes = true;
                index += 1;
                continue;
            }

            let unit = units.unit_at(index);
            let cell_width = u16::try_from(unit.cell_width).unwrap_or(u16::MAX);
            if cell_width > 0 && u32::from(self.column) + u32::from(cell_width) - 1 > u32::from(self.columns) {
                self.row = self.row.saturating_add(1);
                self.column = 1;
                self.row_has_bytes = false;
                if self.window_filled() {
                    return Ok(false);
                }
                let prefix_width = visible_width_ignoring_ansi(soft_wrap_prefix);
                if prefix_width > 0 && prefix_width + unit.cell_width <= usize::from(self.columns) {
                    self.emit(soft_wrap_prefix)?;
                    self.column = 1 + u16::try_from(prefix_width).unwrap_or(u16::MAX);
                    self.row_has_bytes = true;
                }
            }
            self.emit(&bytes[index..index + unit.byte_len])?;
            self.row_has_bytes = true;
            if cell_width > 0 {
                self.column = self.column.saturating_add(cell_width);
            }
            index += unit.byte_len;
        }
        Ok(!self.window_filled())
    }

    fn into_bytes(mut self) -> Vec<u8> {
        self.window.take().expect("only a window walker produces bytes").output
    }
}

fn logical_line_count(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    bytes.iter().filter(|&&byte| byte == b'\n').count() + usize::from(bytes.last() != Some(&b'\n'))
}

fn prefix_through_logical_lines(bytes: &[u8], max_lines: usize) -> &[u8] {
    if max_lines == 0 {
        return &bytes[..0];
    }
    let mut cursor = 0;
    let mut lines = 0;
    while cursor < bytes.len() && lines < max_lines {
        let Some(newline) = bytes[cursor..].iter().position(|&byte| byte == b'\n') else {
            return bytes;
        };
        cursor += newline + 1;
        lines += 1;
    }
    &bytes[..cursor]
}

/// Finds the first content byte in a tool-result envelope.
#[must_use]
pub fn content_envelope_start(body: &[u8]) -> Option<usize> {
    let mut start = 0;
    if body.starts_with(b"<path>") {
        let path_close = body.windows(b"</path>".len()).position(|window| window == b"</path>")?;
        start = path_close + b"</path>".len();
        while matches!(body.get(start), Some(b'\n' | b'\r')) {
            start += 1;
        }
    }
    if !body.get(start..)?.starts_with(b"<content>") {
        return None;
    }
    start += b"<content>".len();
    while matches!(body.get(start), Some(b'\n' | b'\r')) {
        start += 1;
    }
    Some(start)
}

/// Selects content inside a complete tool-result envelope, falling back to the
/// whole result when the envelope is incomplete.
#[must_use]
pub fn stored_result_presentation_range(body: &[u8], kind: StoredResultKind) -> StoredResultRange {
    if matches!(
        kind,
        StoredResultKind::CommandArtifact | StoredResultKind::CommandReplay
    ) {
        return StoredResultRange {
            start: 0,
            end: body.len(),
        };
    }
    let Some(start) = content_envelope_start(body) else {
        return StoredResultRange {
            start: 0,
            end: body.len(),
        };
    };
    let mut end = body.len();
    if body.ends_with(b"</content>") {
        end -= b"</content>".len();
        while end > start && matches!(body[end - 1], b'\n' | b'\r') {
            end -= 1;
        }
    } else {
        return StoredResultRange {
            start: 0,
            end: body.len(),
        };
    }
    if end < start {
        StoredResultRange {
            start: 0,
            end: body.len(),
        }
    } else {
        StoredResultRange { start, end }
    }
}

fn write_secondary_line_prefix(output: &mut Vec<u8>, styles: Styles<'_>, prefix: &[u8]) {
    if let Some(rest) = prefix.strip_prefix(b"\xe2\x94\x82") {
        output.extend_from_slice(styles.reset_style);
        output.extend_from_slice(b"\xe2\x94\x82");
        output.extend_from_slice(styles.dim_style);
        output.extend_from_slice(rest);
    } else {
        output.extend_from_slice(styles.dim_style);
        output.extend_from_slice(prefix);
    }
}

fn begin_secondary_rail_line(output: &mut Vec<u8>, styles: Styles<'_>) {
    output.extend_from_slice(styles.reset_style);
    output.extend_from_slice(b"\xe2\x94\x82");
    output.extend_from_slice(styles.dim_style);
}

fn end_secondary_rail_line(output: &mut Vec<u8>, styles: Styles<'_>) {
    output.extend_from_slice(styles.reset_style);
    output.push(b'\n');
}

fn write_secondary_rail_line(output: &mut Vec<u8>, styles: Styles<'_>, text: &[u8]) {
    begin_secondary_rail_line(output, styles);
    output.extend_from_slice(text);
    end_secondary_rail_line(output, styles);
}

fn write_secondary_prefixed_line(output: &mut Vec<u8>, styles: Styles<'_>, prefix: &[u8], text: &[u8]) {
    write_secondary_line_prefix(output, styles, prefix);
    output.extend_from_slice(text);
    output.extend_from_slice(styles.reset_style);
    output.push(b'\n');
}

#[derive(Debug, Default)]
struct TerminalSafeIndentedWriter {
    encoder: TerminalSafeEncoder,
    line_start: bool,
    prefix: Vec<u8>,
    line_suffix: Vec<u8>,
}

impl TerminalSafeIndentedWriter {
    fn new(prefix: &[u8], line_suffix: &[u8]) -> Self {
        Self {
            encoder: TerminalSafeEncoder::default(),
            line_start: true,
            prefix: prefix.to_vec(),
            line_suffix: line_suffix.to_vec(),
        }
    }

    fn append(&mut self, output: &mut Vec<u8>, raw: &[u8]) {
        let mut start = 0;
        while start < raw.len() {
            let separator = raw[start..]
                .iter()
                .position(|byte| matches!(byte, b'\n' | b'\t'))
                .map_or(raw.len(), |offset| start + offset);
            if separator == raw.len() {
                break;
            }
            self.write_prefix(output);
            self.encode(output, &raw[start..separator], true);
            if raw[separator] == b'\n' {
                output.extend_from_slice(&self.line_suffix);
                output.push(b'\n');
                self.line_start = true;
            } else {
                output.extend_from_slice(b"    ");
            }
            start = separator + 1;
        }
        if start < raw.len() {
            self.write_prefix(output);
            self.encode(output, &raw[start..], false);
        }
    }

    fn finish(&mut self, output: &mut Vec<u8>) {
        if !self.line_start {
            self.encode(output, &[], true);
            output.extend_from_slice(&self.line_suffix);
        }
    }

    fn write_prefix(&mut self, output: &mut Vec<u8>) {
        if self.line_start {
            output.extend_from_slice(&self.prefix);
            self.line_start = false;
        }
    }

    fn encode(&mut self, output: &mut Vec<u8>, raw: &[u8], finish: bool) {
        let mut encoded = String::new();
        self.encoder.push(raw, &mut encoded);
        if finish {
            self.encoder.finish(&mut encoded);
        }
        output.extend_from_slice(encoded.as_bytes());
    }
}

async fn append_merged_command_source<F>(
    walker: &mut ProjectionRowWalker<'_, F>,
    capability: &mut SessionChildCapability,
    replay_store: Option<&dyn ReplaySpoolStore>,
    styles: Styles<'_>,
    stored: &StoredResult,
) -> Result<bool, StoredResultReadError>
where
    F: FnMut() -> bool,
{
    let order_bytes = CommandByteReader::<fn() -> bool>::open(capability, replay_store, stored, None).await?;
    let mut order = RecordOrderReader::new(order_bytes);
    let stdout_generation_bytes =
        CommandByteReader::<fn() -> bool>::open(capability, replay_store, stored, None).await?;
    let stderr_generation_bytes =
        CommandByteReader::<fn() -> bool>::open(capability, replay_store, stored, None).await?;
    let mut generations = [
        StreamGenerationReader::new(Stream::Stdout, stdout_generation_bytes),
        StreamGenerationReader::new(Stream::Stderr, stderr_generation_bytes),
    ];
    let mut projections = [
        StreamProjectionReader::open(capability, replay_store, stored, Stream::Stdout).await?,
        StreamProjectionReader::open(capability, replay_store, stored, Stream::Stderr).await?,
    ];

    let mut record_ordinal = 0;
    while let Some(stream) = order.next_record().await? {
        let generation = generations[stream.index()]
            .next_record()
            .await?
            .ok_or(StoredResultReadError::CommandProjectionRecordMissing)?;
        let in_range =
            record_ordinal >= stored.start_record && stored.end_record.is_none_or(|end| record_ordinal < end);
        if !projections[stream.index()]
            .project_next(walker, styles, generation, generation.valid && in_range)
            .await?
        {
            return Ok(false);
        }
        record_ordinal += usize::from(generation.valid);
    }
    if record_ordinal < stored.start_record || stored.end_record.is_some_and(|end| record_ordinal < end) {
        return Err(StoredResultReadError::CommandProjectionRecordMissing);
    }
    Ok(true)
}

async fn count_stored_command_records(
    capability: &mut SessionChildCapability,
    replay_store: Option<&dyn ReplaySpoolStore>,
    stored: &StoredResult,
) -> Result<usize, StoredResultReadError> {
    let order_bytes = CommandByteReader::<fn() -> bool>::open(capability, replay_store, stored, None).await?;
    let mut order = RecordOrderReader::new(order_bytes);
    let stdout_generation_bytes =
        CommandByteReader::<fn() -> bool>::open(capability, replay_store, stored, None).await?;
    let stderr_generation_bytes =
        CommandByteReader::<fn() -> bool>::open(capability, replay_store, stored, None).await?;
    let mut generations = [
        StreamGenerationReader::new(Stream::Stdout, stdout_generation_bytes),
        StreamGenerationReader::new(Stream::Stderr, stderr_generation_bytes),
    ];
    let mut record_ordinal = 0;
    let mut selected = 0;
    while let Some(stream) = order.next_record().await? {
        let generation = generations[stream.index()]
            .next_record()
            .await?
            .ok_or(StoredResultReadError::CommandProjectionRecordMissing)?;
        if !generation.valid {
            continue;
        }
        if record_ordinal >= stored.start_record && stored.end_record.is_none_or(|end| record_ordinal < end) {
            selected += 1;
        }
        record_ordinal += 1;
    }
    if record_ordinal < stored.start_record || stored.end_record.is_some_and(|end| record_ordinal < end) {
        return Err(StoredResultReadError::CommandProjectionRecordMissing);
    }
    Ok(selected)
}

async fn append_review_command_stored_result<F>(
    walker: &mut ProjectionRowWalker<'_, F>,
    capability: &mut SessionChildCapability,
    replay_store: Option<&dyn ReplaySpoolStore>,
    styles: Styles<'_>,
    stored: &StoredResult,
) -> Result<bool, StoredResultReadError>
where
    F: FnMut() -> bool,
{
    let total_lines = count_stored_command_records(capability, replay_store, stored).await?;
    let metadata = secondary_rail_line(
        styles,
        format!("  {total_lines} output line{}", if total_lines == 1 { "" } else { "s" }).as_bytes(),
    );
    if !walker.append(&metadata)? {
        return Ok(false);
    }
    let mut preview = stored.clone();
    preview.end_record = Some(
        preview
            .start_record
            .saturating_add(total_lines.min(REVIEW_DETAIL_LINE_LIMIT)),
    );
    if !append_merged_command_source(walker, capability, replay_store, styles, &preview).await? {
        return Ok(false);
    }
    if total_lines > REVIEW_DETAIL_LINE_LIMIT {
        let remaining = total_lines - REVIEW_DETAIL_LINE_LIMIT;
        let hint = secondary_rail_line(
            styles,
            format!(
                "  {remaining} more line{} · → to expand",
                if remaining == 1 { "" } else { "s" }
            )
            .as_bytes(),
        );
        return walker.append(&hint).map_err(StoredResultReadError::from);
    }
    Ok(true)
}

async fn append_full_tool_stored_result<F>(
    walker: &mut ProjectionRowWalker<'_, F>,
    capability: &mut SessionChildCapability,
    replay_store: Option<&dyn ReplaySpoolStore>,
    styles: Styles<'_>,
    stored: &StoredResult,
) -> Result<bool, StoredResultReadError>
where
    F: FnMut() -> bool,
{
    let mut source = StoredResultSourceStream::open(capability, replay_store, stored).await?;
    let styled_prefix = styled_secondary_line_prefix(styles, &stored.line_prefix);
    source.terminal_safe.prefix.clone_from(&styled_prefix);
    source
        .terminal_safe
        .line_suffix
        .clone_from(&styles.reset_style.to_vec());
    while source.has_more() {
        let page = source.read_next_page().await?;
        let mut encoded = Vec::new();
        source.append_page(&mut encoded, &page);
        if !walker.append_with_soft_wrap_prefix(&encoded, &styled_prefix)? {
            return Ok(false);
        }
    }
    let mut tail = Vec::new();
    source.append_tail(&mut tail);
    walker
        .append_with_soft_wrap_prefix(&tail, &styled_prefix)
        .map_err(StoredResultReadError::from)
}

async fn append_review_tool_stored_result<F>(
    walker: &mut ProjectionRowWalker<'_, F>,
    capability: &mut SessionChildCapability,
    replay_store: Option<&dyn ReplaySpoolStore>,
    styles: Styles<'_>,
    stored: &StoredResult,
) -> Result<bool, StoredResultReadError>
where
    F: FnMut() -> bool,
{
    let mut source = StoredResultSourceStream::open(capability, replay_store, stored).await?;
    let styled_prefix = styled_secondary_line_prefix(styles, &stored.line_prefix);
    let mut preview = Vec::new();
    let mut total_lines = 0_usize;
    let mut has_bytes = false;
    let mut last_was_newline = false;
    let mut preview_line_bytes = 0_usize;
    let mut preview_truncated = false;
    let preview_line_byte_cap = usize::from(walker.columns).saturating_mul(16).max(256);
    while source.has_more() {
        let page = source.read_next_page().await?;
        for byte in page {
            has_bytes = true;
            last_was_newline = byte == b'\n';
            if total_lines < REVIEW_DETAIL_LINE_LIMIT {
                if byte == b'\n' {
                    preview.push(byte);
                    preview_line_bytes = 0;
                } else if preview_line_bytes < preview_line_byte_cap {
                    preview.push(byte);
                    preview_line_bytes += 1;
                } else {
                    preview_truncated = true;
                }
            }
            total_lines += usize::from(byte == b'\n');
        }
    }
    total_lines += usize::from(has_bytes && !last_was_newline);

    let mut metadata = Vec::new();
    write_secondary_rail_line(
        &mut metadata,
        styles,
        format!(
            "  {total_lines} line{} · {} B",
            if total_lines == 1 { "" } else { "s" },
            source.range.end - source.range.start
        )
        .as_bytes(),
    );
    if !walker.append_with_soft_wrap_prefix(&metadata, &styled_prefix)? {
        return Ok(false);
    }

    let mut encoded = terminal_safe_indented(&preview, &styled_prefix, styles.reset_style);
    if !encoded.is_empty() && !encoded.ends_with(b"\n") {
        encoded.push(b'\n');
    }
    if !walker.append_with_soft_wrap_prefix(&encoded, &styled_prefix)? {
        return Ok(false);
    }
    let hint = if total_lines > REVIEW_DETAIL_LINE_LIMIT {
        let remaining = total_lines - REVIEW_DETAIL_LINE_LIMIT;
        Some(format!(
            "  {remaining} more line{} · → to expand",
            if remaining == 1 { "" } else { "s" }
        ))
    } else if preview_truncated {
        Some("  line clipped · → to expand".to_owned())
    } else {
        None
    };
    if let Some(hint) = hint {
        let line = secondary_rail_line(styles, hint.as_bytes());
        return walker
            .append_with_soft_wrap_prefix(&line, &styled_prefix)
            .map_err(StoredResultReadError::from);
    }
    Ok(true)
}

async fn append_stored_result_content<F>(
    walker: &mut ProjectionRowWalker<'_, F>,
    capability: Option<&mut SessionChildCapability>,
    replay_store: Option<&dyn ReplaySpoolStore>,
    styles: Styles<'_>,
    stored: &StoredResult,
) -> Result<bool, StoredResultReadError>
where
    F: FnMut() -> bool,
{
    let capability = capability.ok_or(StoredResultReadError::CapabilityUnavailable)?;
    if stored.kind != StoredResultKind::ToolResult {
        if stored.detail_depth == DetailDepth::Review {
            return append_review_command_stored_result(walker, capability, replay_store, styles, stored).await;
        }
        let keep_scanning = append_merged_command_source(walker, capability, replay_store, styles, stored).await?;
        if keep_scanning && stored.required_replay_unavailable {
            let marker = secondary_rail_line(styles, b" \xe2\x80\xa6 full output unavailable");
            return walker.append(&marker).map_err(StoredResultReadError::from);
        }
        return Ok(keep_scanning);
    }
    if stored.detail_depth == DetailDepth::Review {
        append_review_tool_stored_result(walker, capability, replay_store, styles, stored).await
    } else {
        append_full_tool_stored_result(walker, capability, replay_store, styles, stored).await
    }
}

fn append_stored_result_fallback<F>(
    walker: &mut ProjectionRowWalker<'_, F>,
    styles: Styles<'_>,
    stored: &StoredResult,
) -> Result<bool, ProjectionError>
where
    F: FnMut() -> bool,
{
    let bytes = if stored.detail_depth == DetailDepth::Review {
        if stored.retained_command_fallback_is_bounded_review {
            stored.retained_command_fallback.clone().unwrap_or_default()
        } else {
            review_fallback_lines(&stored_result_fallback_bytes(stored, styles), styles, walker.columns)
        }
    } else if stored.required_replay_unavailable {
        stored
            .retained_command_fallback
            .clone()
            .unwrap_or_else(|| stored_result_fallback_bytes(stored, styles))
    } else {
        let mut bytes = stored_result_fallback_bytes(stored, styles);
        if let Some(retained) = &stored.retained_command_fallback {
            bytes.extend_from_slice(retained);
        }
        bytes
    };
    if !walker.append(&bytes)? {
        return Ok(false);
    }
    if stored.required_replay_unavailable {
        let marker = secondary_rail_line(styles, b" \xe2\x80\xa6 full output unavailable");
        return walker.append(&marker);
    }
    Ok(true)
}

enum ProjectionWalk {
    Complete(Option<u32>),
    StoredSegmentDegraded,
}

#[derive(Default)]
struct ProjectionWalkCapture<'a> {
    item_rows: Option<&'a mut Vec<ProjectionItemRow>>,
    segment_checkpoints: Option<&'a mut Vec<ProjectionCheckpoint>>,
}

async fn walk_projection_segments<F>(
    projection: &mut Projection,
    mut capability: Option<&mut SessionChildCapability>,
    replay_store: Option<&dyn ReplaySpoolStore>,
    walker: &mut ProjectionRowWalker<'_, F>,
    start_segment_index: usize,
    start_item_index: usize,
    mut capture: ProjectionWalkCapture<'_>,
) -> Result<ProjectionWalk, ProjectionRenderError>
where
    F: FnMut() -> bool,
{
    let styles = projection.styles.clone();
    let mut anchor_row = None;
    let mut boundary_index = start_item_index;
    for segment_index in start_segment_index..projection.segments.len() {
        if let Some(checkpoints) = capture.segment_checkpoints.as_deref_mut() {
            checkpoints.push(walker.checkpoint());
        }
        while projection
            .item_boundaries
            .get(boundary_index)
            .is_some_and(|boundary| boundary.segment_index == segment_index)
        {
            if let Some(rows) = capture.item_rows.as_deref_mut() {
                rows.push(ProjectionItemRow {
                    entry_id: projection.item_boundaries[boundary_index].entry_id,
                    row: walker.total_rows(),
                });
            }
            boundary_index += 1;
        }
        if projection.anchor_segment_index == Some(segment_index) {
            anchor_row = Some(walker.total_rows());
        }

        let keep_scanning = match projection.segments[segment_index].clone() {
            Segment::Static(bytes) => walker.append(&bytes)?,
            Segment::StoredResult(stored) if stored.unavailable => {
                append_stored_result_fallback(walker, styles.borrowed(), &stored)?
            }
            Segment::StoredResult(stored) => {
                match append_stored_result_content(
                    walker,
                    capability.as_deref_mut(),
                    replay_store,
                    styles.borrowed(),
                    &stored,
                )
                .await
                {
                    Ok(keep_scanning) => keep_scanning,
                    Err(StoredResultReadError::InputPending(error)) => {
                        return Err(ProjectionError::InputPending(error).into());
                    }
                    Err(StoredResultReadError::Projection(error)) => {
                        return Err(error.into());
                    }
                    Err(_) => {
                        let Segment::StoredResult(stored) = &mut projection.segments[segment_index] else {
                            unreachable!("the cloned segment was persisted")
                        };
                        degrade_stored_result(stored);
                        projection.invalidate_measurement();
                        return Ok(ProjectionWalk::StoredSegmentDegraded);
                    }
                }
            }
        };
        if !keep_scanning {
            break;
        }
    }
    if let Some(rows) = capture.item_rows {
        while let Some(boundary) = projection.item_boundaries.get(boundary_index) {
            rows.push(ProjectionItemRow {
                entry_id: boundary.entry_id,
                row: walker.total_rows(),
            });
            boundary_index += 1;
        }
    }
    if projection.anchor_segment_index == Some(projection.segments.len()) {
        anchor_row = Some(walker.total_rows());
    }
    Ok(ProjectionWalk::Complete(anchor_row))
}

/// Measures static and persisted projection segments through the same
/// width-aware walk used by viewport extraction.
pub async fn measure_projection_interruptible<F>(
    projection: &mut Projection,
    mut capability: Option<&mut SessionChildCapability>,
    replay_store: Option<&dyn ReplaySpoolStore>,
    columns: u16,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<ProjectionMeasurement, ProjectionRenderError>
where
    F: FnMut() -> bool,
{
    loop {
        if let Some(measurement) = projection.measurement(columns) {
            return Ok(measurement);
        }
        let prefix = projection.measurement_prefix.filter(|prefix| {
            prefix.columns == columns
                && prefix.segment_count <= projection.segments.len()
                && prefix.item_count <= projection.item_boundaries.len()
        });
        let start_segment = prefix.map_or(0, |value| value.segment_count);
        let start_item = prefix.map_or(0, |value| value.item_count);
        let mut walker = if let Some(prefix) = prefix {
            ProjectionRowWalker::init_measure_at(columns, prefix.checkpoint, checkpoint.as_deref_mut())
        } else {
            ProjectionRowWalker::init_measure(columns, checkpoint.as_deref_mut())
        };
        let mut item_rows =
            projection.measured_item_rows[..start_item.min(projection.measured_item_rows.len())].to_vec();
        let mut segment_checkpoints = projection.measured_segment_checkpoints
            [..start_segment.min(projection.measured_segment_checkpoints.len())]
            .to_vec();
        let walked = walk_projection_segments(
            projection,
            capability.as_deref_mut(),
            replay_store,
            &mut walker,
            start_segment,
            start_item,
            ProjectionWalkCapture {
                item_rows: Some(&mut item_rows),
                segment_checkpoints: Some(&mut segment_checkpoints),
            },
        )
        .await?;
        let ProjectionWalk::Complete(suffix_anchor) = walked else {
            continue;
        };
        let anchor_row = suffix_anchor.or_else(|| prefix.and_then(|value| value.anchor_row));
        let total_rows = walker.total_rows();
        projection.record_measurement(columns, total_rows, anchor_row, item_rows.clone(), segment_checkpoints);
        return Ok(ProjectionMeasurement {
            total_rows,
            anchor_row,
            item_rows,
        });
    }
}

/// Measures a projection without interruption polling.
pub async fn measure_projection(
    projection: &mut Projection,
    capability: Option<&mut SessionChildCapability>,
    replay_store: Option<&dyn ReplaySpoolStore>,
    columns: u16,
) -> Result<ProjectionMeasurement, ProjectionRenderError> {
    measure_projection_interruptible::<fn() -> bool>(projection, capability, replay_store, columns, None).await
}

#[allow(clippy::too_many_arguments)]
async fn render_projection_window<F>(
    projection: &mut Projection,
    capability: Option<&mut SessionChildCapability>,
    replay_store: Option<&dyn ReplaySpoolStore>,
    columns: u16,
    visible_rows: u16,
    scroll_offset: u32,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, ProjectionRenderError>
where
    F: FnMut() -> bool,
{
    let start = projection.window_start(columns, scroll_offset);
    let mut walker =
        ProjectionRowWalker::init_window_at(columns, scroll_offset, visible_rows, start.checkpoint, checkpoint);
    walker.max_output_bytes = max_bytes;
    let walked = walk_projection_segments(
        projection,
        capability,
        replay_store,
        &mut walker,
        start.segment_index,
        0,
        ProjectionWalkCapture::default(),
    )
    .await?;
    match walked {
        ProjectionWalk::Complete(_) => Ok(Some(walker.into_bytes())),
        ProjectionWalk::StoredSegmentDegraded => Ok(None),
    }
}

/// Renders a fixed projection viewport with bounded interruption checks.
pub async fn render_projection_viewport_source_interruptible<F>(
    projection: &mut Projection,
    capability: Option<&mut SessionChildCapability>,
    replay_store: Option<&dyn ReplaySpoolStore>,
    columns: u16,
    visible_rows: u16,
    scroll_offset: u32,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Vec<u8>, ProjectionRenderError>
where
    F: FnMut() -> bool,
{
    render_projection_viewport_source_bounded_interruptible(
        projection,
        capability,
        replay_store,
        columns,
        visible_rows,
        scroll_offset,
        usize::MAX,
        checkpoint,
    )
    .await
}

/// Renders a fixed projection viewport capped at `max_bytes`.
#[allow(clippy::too_many_arguments)]
pub async fn render_projection_viewport_source_bounded_interruptible<F>(
    projection: &mut Projection,
    mut capability: Option<&mut SessionChildCapability>,
    replay_store: Option<&dyn ReplaySpoolStore>,
    columns: u16,
    visible_rows: u16,
    scroll_offset: u32,
    max_bytes: usize,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Vec<u8>, ProjectionRenderError>
where
    F: FnMut() -> bool,
{
    if columns == 0 || visible_rows == 0 {
        return Err(ProjectionError::InvalidViewport.into());
    }
    loop {
        if let Some(bytes) = render_projection_window(
            projection,
            capability.as_deref_mut(),
            replay_store,
            columns,
            visible_rows,
            scroll_offset,
            checkpoint.as_deref_mut(),
            max_bytes,
        )
        .await?
        {
            return Ok(bytes);
        }
    }
}

/// Renders a fixed projection viewport without interruption polling.
pub async fn render_projection_viewport_source(
    projection: &mut Projection,
    capability: Option<&mut SessionChildCapability>,
    replay_store: Option<&dyn ReplaySpoolStore>,
    columns: u16,
    visible_rows: u16,
    scroll_offset: u32,
) -> Result<Vec<u8>, ProjectionRenderError> {
    render_projection_viewport_source_interruptible::<fn() -> bool>(
        projection,
        capability,
        replay_store,
        columns,
        visible_rows,
        scroll_offset,
        None,
    )
    .await
}

/// Measures a projection, selects an offset from that measurement, and renders
/// the matching viewport. Degradation restarts both selection and rendering.
pub async fn render_projection_viewport_source_with_selector_interruptible<F>(
    projection: &mut Projection,
    mut capability: Option<&mut SessionChildCapability>,
    replay_store: Option<&dyn ReplaySpoolStore>,
    columns: u16,
    visible_rows: u16,
    selector: &mut impl ViewportOffsetSelector,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Vec<u8>, ProjectionRenderError>
where
    F: FnMut() -> bool,
{
    if columns == 0 || visible_rows == 0 {
        return Err(ProjectionError::InvalidViewport.into());
    }
    loop {
        let measurement = measure_projection_interruptible(
            projection,
            capability.as_deref_mut(),
            replay_store,
            columns,
            checkpoint.as_deref_mut(),
        )
        .await?;
        let offset = selector.select_offset(&measurement, visible_rows);
        if let Some(bytes) = render_projection_window(
            projection,
            capability.as_deref_mut(),
            replay_store,
            columns,
            visible_rows,
            offset,
            checkpoint.as_deref_mut(),
            usize::MAX,
        )
        .await?
        {
            return Ok(bytes);
        }
    }
}

/// Selects and renders a projection viewport without interruption polling.
pub async fn render_projection_viewport_source_with_selector(
    projection: &mut Projection,
    capability: Option<&mut SessionChildCapability>,
    replay_store: Option<&dyn ReplaySpoolStore>,
    columns: u16,
    visible_rows: u16,
    selector: &mut impl ViewportOffsetSelector,
) -> Result<Vec<u8>, ProjectionRenderError> {
    render_projection_viewport_source_with_selector_interruptible::<fn() -> bool>(
        projection,
        capability,
        replay_store,
        columns,
        visible_rows,
        selector,
        None,
    )
    .await
}

fn append_review_lines(output: &mut Vec<u8>, bytes: &[u8], styles: Styles<'_>) -> bool {
    let total_lines = logical_line_count(bytes);
    let preview = prefix_through_logical_lines(bytes, REVIEW_DETAIL_LINE_LIMIT);
    begin_secondary_rail_line(output, styles);
    output.extend_from_slice(format!("  {total_lines} line{}", if total_lines == 1 { "" } else { "s" }).as_bytes());
    end_secondary_rail_line(output, styles);
    output.extend_from_slice(preview);
    if !preview.is_empty() && preview.last() != Some(&b'\n') {
        output.push(b'\n');
    }
    if total_lines > REVIEW_DETAIL_LINE_LIMIT {
        let remaining = total_lines - REVIEW_DETAIL_LINE_LIMIT;
        begin_secondary_rail_line(output, styles);
        output.extend_from_slice(
            format!(
                "  {remaining} more line{} · → to expand",
                if remaining == 1 { "" } else { "s" }
            )
            .as_bytes(),
        );
        end_secondary_rail_line(output, styles);
    }
    !preview.is_empty() || total_lines > REVIEW_DETAIL_LINE_LIMIT
}

impl Projection {
    /// Measures static projection segments while allowing pending input to
    /// interrupt bounded work.
    pub fn measure_static_interruptible<F>(
        &mut self,
        columns: u16,
        checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<ProjectionMeasurement, ProjectionError>
    where
        F: FnMut() -> bool,
    {
        if let Some(measurement) = self.measurement(columns) {
            return Ok(measurement);
        }

        let prefix = self.measurement_prefix.filter(|prefix| prefix.columns == columns);
        let start_segment = prefix.map_or(0, |value| value.segment_count);
        let start_item = prefix.map_or(0, |value| value.item_count);
        let mut walker = if let Some(prefix) = prefix {
            ProjectionRowWalker::init_measure_at(columns, prefix.checkpoint, checkpoint)
        } else {
            ProjectionRowWalker::init_measure(columns, checkpoint)
        };
        let mut item_rows = self.measured_item_rows[..start_item.min(self.measured_item_rows.len())].to_vec();
        let mut segment_checkpoints =
            self.measured_segment_checkpoints[..start_segment.min(self.measured_segment_checkpoints.len())].to_vec();
        let mut boundary_index = start_item;
        let mut anchor_row = prefix.and_then(|value| value.anchor_row);

        for (segment_index, segment) in self.segments.iter().enumerate().skip(start_segment) {
            segment_checkpoints.push(walker.checkpoint());
            while self
                .item_boundaries
                .get(boundary_index)
                .is_some_and(|boundary| boundary.segment_index == segment_index)
            {
                item_rows.push(ProjectionItemRow {
                    entry_id: self.item_boundaries[boundary_index].entry_id,
                    row: walker.total_rows(),
                });
                boundary_index += 1;
            }
            if self.anchor_segment_index == Some(segment_index) {
                anchor_row = Some(walker.total_rows());
            }
            if let Segment::Static(bytes) = segment {
                let _ = walker.append(bytes)?;
            }
        }
        while let Some(boundary) = self.item_boundaries.get(boundary_index) {
            item_rows.push(ProjectionItemRow {
                entry_id: boundary.entry_id,
                row: walker.total_rows(),
            });
            boundary_index += 1;
        }
        if self.anchor_segment_index == Some(self.segments.len()) {
            anchor_row = Some(walker.total_rows());
        }

        let total_rows = walker.total_rows();
        self.record_measurement(columns, total_rows, anchor_row, item_rows.clone(), segment_checkpoints);
        Ok(ProjectionMeasurement {
            total_rows,
            anchor_row,
            item_rows,
        })
    }

    /// Extracts a viewport from static projection segments.
    pub fn render_static_window_interruptible<F>(
        &self,
        columns: u16,
        visible_rows: u16,
        scroll_offset: u32,
        checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Vec<u8>, ProjectionError>
    where
        F: FnMut() -> bool,
    {
        if columns == 0 || visible_rows == 0 {
            return Err(ProjectionError::InvalidViewport);
        }
        let start = self.window_start(columns, scroll_offset);
        let mut walker = if start == ProjectionWindowStart::default() {
            ProjectionRowWalker::init_window(columns, scroll_offset, visible_rows, checkpoint)
        } else {
            ProjectionRowWalker::init_window_at(columns, scroll_offset, visible_rows, start.checkpoint, checkpoint)
        };
        for segment in self.segments.iter().skip(start.segment_index) {
            if let Segment::Static(bytes) = segment
                && !walker.append(bytes)?
            {
                break;
            }
        }
        Ok(walker.into_bytes())
    }
}

/// Produces the bounded review-line presentation used by full transcript
/// details.
#[must_use]
pub fn render_review_preview(bytes: &[u8], styles: Styles<'_>) -> Vec<u8> {
    let mut output = Vec::new();
    append_review_lines(&mut output, bytes, styles);
    output
}

/// Reflows and bounds a diff to review depth.
#[must_use]
pub fn render_review_diff_lines(bytes: &[u8], styles: Styles<'_>, columns: u16) -> Vec<u8> {
    let total_lines = logical_line_count(bytes);
    let preview = prefix_through_logical_lines(bytes, REVIEW_DETAIL_LINE_LIMIT);
    let mut output = transcript_blocks::reflow_diff_block(preview, columns);
    if !preview.is_empty() && !preview.ends_with(b"\n") {
        output.push(b'\n');
    }
    if total_lines > REVIEW_DETAIL_LINE_LIMIT {
        output.extend_from_slice(b"  ");
        let remaining = total_lines - REVIEW_DETAIL_LINE_LIMIT;
        write_secondary_rail_line(
            &mut output,
            styles,
            format!(
                "  {remaining} more line{} · → to expand",
                if remaining == 1 { "" } else { "s" }
            )
            .as_bytes(),
        );
    }
    output
}

/// Removes a validated full-diff marker envelope.
#[must_use]
pub fn marked_diff_content(bytes: &[u8]) -> Option<&[u8]> {
    marked_diff_block_id(bytes)?;
    let marker_end = bytes[DIFF_BLOCK_START_PREFIX.len()..]
        .iter()
        .position(|&byte| byte == 0x07)?
        + DIFF_BLOCK_START_PREFIX.len();
    let content_start = marker_end + 1;
    let content_end = bytes
        .windows(DIFF_BLOCK_END_PREFIX.len())
        .rposition(|window| window == DIFF_BLOCK_END_PREFIX)?;
    (content_end >= content_start).then_some(&bytes[content_start..content_end])
}

/// Whether a semantic argument is already visible in an unclipped tool
/// heading.
///
/// The heading shows only the status's first line, and the substring match
/// can hit by coincidence (a short value such as `y` occurs inside many
/// commands), so only statuses that fit one row count: wrapped headings are
/// longer and would hide more arguments by chance.
#[must_use]
pub fn argument_visible_in_tool_heading(entries: &[TranscriptEntry], entry_id: u32, value: &str, columns: u16) -> bool {
    if value.is_empty() {
        return false;
    }
    entries
        .iter()
        .find(|entry| entry.id() == entry_id)
        .is_some_and(|entry| match entry {
            TranscriptEntry::RawBytes {
                bytes,
                class: RawEntryClass::ToolStatus,
                ..
            } => {
                let heading_end = bytes
                    .iter()
                    .position(|byte| matches!(byte, b'\r' | b'\n'))
                    .unwrap_or(bytes.len());
                let heading = &bytes[..heading_end];
                let mut plain = Vec::with_capacity(heading.len());
                let mut index = 0;
                while index < heading.len() {
                    let end = ansi_sequence_end(heading, index);
                    if end > index {
                        index = end;
                    } else {
                        plain.push(heading[index]);
                        index += 1;
                    }
                }
                plain.windows(value.len()).any(|window| window == value.as_bytes())
                    && visible_width_ignoring_ansi(bytes) <= usize::from(columns)
            }
            _ => false,
        })
}

/// Whether the entry immediately after a tool detail is a retained full diff.
#[must_use]
pub fn detail_has_adjacent_full_diff<R>(entries: &[TranscriptEntry], entry_id: u32, resolver: &R) -> bool
where
    R: FullDiffResolver + ?Sized,
{
    let Some(index) = entries.iter().position(|entry| entry.id() == entry_id) else {
        return false;
    };
    let Some(TranscriptEntry::RawBytes {
        inline_hidden: false,
        bytes,
        class: RawEntryClass::DiffBlock,
        ..
    }) = entries.get(index + 1)
    else {
        return false;
    };
    let Some(id) = marked_diff_block_id(bytes) else {
        return false;
    };
    resolver.full_for_marker(id.value()).is_some()
}

/// Renders semantic JSON arguments omitted from a clipped tool heading.
#[must_use]
pub fn render_full_semantic_arguments(
    entries: &[TranscriptEntry],
    detail: &ToolDetailRecord,
    styles: Styles<'_>,
    columns: u16,
) -> Vec<u8> {
    let Some(arguments_json) = detail.arguments_json.as_deref() else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(arguments_json) else {
        let mut output = Vec::new();
        append_terminal_safe_tool_output(
            &mut output,
            styles,
            format!("arguments: {arguments_json}").as_bytes(),
            columns,
        );
        return output;
    };
    let Some(object) = parsed.as_object() else {
        let mut output = Vec::new();
        append_terminal_safe_tool_output(&mut output, styles, format!("arguments: {parsed}").as_bytes(), columns);
        return output;
    };

    let mut output = Vec::new();
    for (key, value) in object {
        if detail.is_captured_command() && key == "action" && value.as_str() == Some("exec") {
            continue;
        }
        if value
            .as_str()
            .is_some_and(|text| argument_visible_in_tool_heading(entries, detail.entry_id, text, columns))
        {
            continue;
        }
        let displayed = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
        append_terminal_safe_tool_output(&mut output, styles, format!("{key}: {displayed}").as_bytes(), columns);
    }
    output
}

/// Terminal-safes and wraps full tool output.
pub fn append_terminal_safe_tool_output(output: &mut Vec<u8>, styles: Styles<'_>, raw: &[u8], columns: u16) {
    append_terminal_safe_tool_output_interruptible::<fn() -> bool>(output, styles, raw, columns, None)
        .expect("no checkpoint can report pending input");
}

/// Terminal-safes and wraps full tool output with bounded interruption checks.
pub fn append_terminal_safe_tool_output_interruptible<F>(
    output: &mut Vec<u8>,
    styles: Styles<'_>,
    raw: &[u8],
    columns: u16,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<(), BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    if raw.is_empty() {
        return Ok(());
    }
    let encoded = terminal_safe_indented(raw, b"", b"");
    let ends_with_newline = encoded.ends_with(b"\n");
    let wrap_source = &encoded[..encoded.len() - usize::from(ends_with_newline)];
    let wrapped = wrap_literal_tool_output_interruptible(wrap_source, columns, checkpoint)?;
    for row in wrapped.split_inclusive(|byte| *byte == b'\n') {
        let newline = row.ends_with(b"\n");
        let content = row.strip_suffix(b"\n").unwrap_or(row);
        if let Some(rest) = content.strip_prefix("│".as_bytes()) {
            output.extend_from_slice(styles.reset_style);
            output.extend_from_slice("│".as_bytes());
            output.extend_from_slice(styles.dim_style);
            output.extend_from_slice(rest);
        } else {
            output.extend_from_slice(styles.dim_style);
            output.extend_from_slice(content);
        }
        output.extend_from_slice(styles.reset_style);
        if newline {
            output.push(b'\n');
        }
    }
    if !wrapped.is_empty() || ends_with_newline {
        output.push(b'\n');
    }
    Ok(())
}

/// Builds the bounded terminal-safe review presentation.
pub fn append_review_terminal_safe(output: &mut Vec<u8>, bytes: &[u8], styles: Styles<'_>, columns: u16) -> bool {
    append_review_terminal_safe_interruptible::<fn() -> bool>(output, bytes, styles, columns, None)
        .expect("no checkpoint can report pending input")
}

/// Builds the bounded terminal-safe review presentation with interruption.
pub fn append_review_terminal_safe_interruptible<F>(
    output: &mut Vec<u8>,
    bytes: &[u8],
    styles: Styles<'_>,
    columns: u16,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<bool, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let total_lines = logical_line_count(bytes);
    begin_secondary_rail_line(output, styles);
    output.extend_from_slice(
        format!(
            "  {total_lines} line{} · {} B",
            if total_lines == 1 { "" } else { "s" },
            bytes.len()
        )
        .as_bytes(),
    );
    end_secondary_rail_line(output, styles);
    append_terminal_safe_tool_output_interruptible(
        output,
        styles,
        prefix_through_logical_lines(bytes, REVIEW_DETAIL_LINE_LIMIT),
        columns,
        checkpoint,
    )?;
    if total_lines > REVIEW_DETAIL_LINE_LIMIT {
        let remaining = total_lines - REVIEW_DETAIL_LINE_LIMIT;
        write_secondary_rail_line(
            output,
            styles,
            format!(
                "  {remaining} more line{} · → to expand",
                if remaining == 1 { "" } else { "s" }
            )
            .as_bytes(),
        );
    }
    Ok(total_lines > 0)
}

/// Escapes terminal controls while retaining newlines and applying a prefix to
/// every logical line.
#[must_use]
pub fn terminal_safe_indented(raw: &[u8], prefix: &[u8], line_suffix: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut writer = TerminalSafeIndentedWriter::new(prefix, line_suffix);
    writer.append(&mut output, raw);
    writer.finish(&mut output);
    output
}

/// Builds the retained preview and unavailable notice for a missing persisted
/// result.
#[must_use]
pub fn stored_result_fallback_bytes(stored: &StoredResult, styles: Styles<'_>) -> Vec<u8> {
    let styled_prefix = styled_secondary_line_prefix(styles, &stored.line_prefix);
    let preview = stored.preview.as_deref().unwrap_or_default();
    let display = content_for_display(preview);
    let mut output = styles.reset_style.to_vec();
    output.extend_from_slice(&terminal_safe_indented(
        display.as_bytes(),
        &styled_prefix,
        styles.reset_style,
    ));
    if !output.ends_with(b"\n") {
        output.push(b'\n');
    }
    output.extend_from_slice(&saved_result_unavailable_line(styles, &stored.line_prefix));
    output
}

/// Bounds fallback detail to three logical lines and adds the appropriate
/// expansion hint.
#[must_use]
pub fn review_fallback_lines(bytes: &[u8], styles: Styles<'_>, columns: u16) -> Vec<u8> {
    let total_lines = logical_line_count(bytes);
    let line_width_cap = usize::from(columns).saturating_mul(16).max(256);
    let mut output = Vec::new();
    let mut start = 0;
    let mut emitted = 0;
    let mut line_clipped = false;
    while start < bytes.len() && emitted < REVIEW_DETAIL_LINE_LIMIT {
        let relative_end = bytes[start..].iter().position(|&byte| byte == b'\n');
        let end = relative_end.map_or(bytes.len(), |offset| start + offset);
        let line = &bytes[start..end];
        let clipped = std::str::from_utf8(line).map_or_else(
            |_| &line[..line.len().min(line_width_cap)],
            |text| width::prefix_by_width_ignoring_ansi(text, line_width_cap).as_bytes(),
        );
        output.extend_from_slice(clipped);
        if clipped.len() < line.len() {
            line_clipped = true;
            output.extend_from_slice(styles.reset_style);
        }
        output.push(b'\n');
        start = relative_end.map_or(bytes.len(), |_| end + 1);
        emitted += 1;
    }
    if total_lines > REVIEW_DETAIL_LINE_LIMIT {
        let remaining = total_lines - REVIEW_DETAIL_LINE_LIMIT;
        write_secondary_rail_line(
            &mut output,
            styles,
            format!(
                "  {remaining} more line{} · → to expand",
                if remaining == 1 { "" } else { "s" }
            )
            .as_bytes(),
        );
    } else if line_clipped {
        write_secondary_rail_line(&mut output, styles, b"  line clipped \xc2\xb7 \xe2\x86\x92 to expand");
    }
    output
}

/// Builds the styled notice appended when a saved result cannot be opened.
#[must_use]
pub fn saved_result_unavailable_line(styles: Styles<'_>, prefix: &[u8]) -> Vec<u8> {
    secondary_prefixed_line(styles, prefix, b"Full saved result unavailable.")
}

/// Writes one styled secondary line with an explicit prefix.
#[must_use]
pub fn secondary_prefixed_line(styles: Styles<'_>, prefix: &[u8], text: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    write_secondary_prefixed_line(&mut output, styles, prefix, text);
    output
}

/// Builds the styled prefix for a secondary detail line.
#[must_use]
pub fn styled_secondary_line_prefix(styles: Styles<'_>, prefix: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    write_secondary_line_prefix(&mut output, styles, prefix);
    output
}

/// Writes one styled secondary connector-rail line.
#[must_use]
pub fn secondary_rail_line(styles: Styles<'_>, text: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    write_secondary_rail_line(&mut output, styles, text);
    output
}

fn append_review_command_block(
    output: &mut Vec<u8>,
    block: &CommandOutputBlock,
    styles: Styles<'_>,
    columns: u16,
    stable_only: bool,
) -> bool {
    let stable_end = if stable_only {
        block
            .overflow_line_index
            .unwrap_or(block.lines.len())
            .min(block.lines.len())
    } else {
        block.lines.len()
    };
    let mut preview = Vec::new();
    let mut shown = 0;
    let mut retained_lines = 0;
    for (line_index, line) in block.lines.iter().enumerate() {
        if !line.visible {
            continue;
        }
        retained_lines += logical_line_count(&line.text);
        if line_index >= stable_end || shown >= REVIEW_DETAIL_LINE_LIMIT {
            continue;
        }
        let mut cursor = 0;
        while cursor < line.text.len() && shown < REVIEW_DETAIL_LINE_LIMIT {
            let relative_end = line.text[cursor..].iter().position(|&byte| byte == b'\n');
            let line_end = relative_end.map_or(line.text.len(), |offset| cursor + offset);
            let byte_cap = usize::from(columns).saturating_mul(16).max(256);
            let bounded = &line.text[cursor..line_end.min(cursor.saturating_add(byte_cap))];
            let rendered = render_command_output_record_with_primary_gutter(styles, bounded, columns);
            let first_row_end = rendered
                .iter()
                .position(|&byte| byte == b'\n')
                .map_or(rendered.len(), |index| index + 1);
            preview.extend_from_slice(&rendered[..first_row_end]);
            cursor = relative_end.map_or(line.text.len(), |_| line_end + 1);
            shown += 1;
        }
    }
    let total_lines = block.total_lines.max(retained_lines);
    write_secondary_rail_line(
        output,
        styles,
        format!("  {total_lines} output line{}", if total_lines == 1 { "" } else { "s" }).as_bytes(),
    );
    output.extend_from_slice(&preview);
    if total_lines > shown {
        let remaining = total_lines - shown;
        write_secondary_rail_line(
            output,
            styles,
            format!(
                "  {remaining} more line{} · → to expand",
                if remaining == 1 { "" } else { "s" }
            )
            .as_bytes(),
        );
    }
    shown > 0 || total_lines > shown
}

fn bounded_review_command_fallback<F>(
    detail: &ToolDetailRecord,
    command_blocks: &[CommandOutputBlock],
    owned_block_index: Option<usize>,
    styles: Styles<'_>,
    columns: u16,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Vec<u8>, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut fallback = Vec::new();
    if let Some(index) = owned_block_index {
        append_review_command_block(&mut fallback, &command_blocks[index], styles, columns, false);
    } else if let Some(result) = detail.result.as_deref() {
        append_review_terminal_safe_interruptible(
            &mut fallback,
            content_for_display(result).as_bytes(),
            styles,
            columns,
            checkpoint,
        )?;
    }
    Ok(fallback)
}

fn degraded_inline_command_fallback(
    entries: &[TranscriptEntry],
    detail: &ToolDetailRecord,
    command_blocks: &[CommandOutputBlock],
    owned_block_index: Option<usize>,
    styles: Styles<'_>,
    columns: u16,
) -> Vec<u8> {
    let mut fallback = Vec::new();
    if let Some(result) = detail.result.as_deref()
        && append_inline_command_result(&mut fallback, styles, result, columns)
    {
        return fallback;
    }
    if let Some(index) = owned_block_index {
        let block = &command_blocks[index];
        if block.can_reconstruct_entries() {
            append_command_block(&mut fallback, block, styles, columns);
        } else {
            append_retained_command_entries(&mut fallback, entries, block);
        }
        if !fallback.is_empty() {
            return fallback;
        }
    }
    if let Some(result) = detail.result.as_deref() {
        fallback.extend_from_slice(&terminal_safe_indented(
            content_for_display(result).as_bytes(),
            b"  ",
            b"",
        ));
    }
    fallback
}

struct ProjectionComposeContext<'source, 'checkpoint, F>
where
    F: FnMut() -> bool,
{
    builder: ProjectionBuilder,
    entries: &'source [TranscriptEntry],
    source_index: ProjectionSourceIndex<'source>,
    entry_actions: &'source [ProjectionAction],
    depth: DetailDepth,
    anchor_entry_id: Option<u32>,
    emitted_command_blocks: Vec<bool>,
    full_diff_resolver: Option<&'source dyn FullDiffResolver>,
    columns: u16,
    entry_index: Cell<usize>,
    checkpoint: RefCell<Option<&'checkpoint mut BuildCheckpoint<F>>>,
    error: Cell<Option<ProjectionError>>,
}

impl<F> ProjectionComposeContext<'_, '_, F>
where
    F: FnMut() -> bool,
{
    fn sync_output(&mut self, output: &mut Vec<u8>) {
        self.builder.static_output().extend_from_slice(&std::mem::take(output));
    }

    fn entry_action(&self) -> &ProjectionAction {
        &self.entry_actions[self.entry_index.get()]
    }

    fn full_diff_for_entry(&self, entry: &TranscriptEntry) -> Option<Vec<u8>> {
        let resolver = self.full_diff_resolver?;
        let TranscriptEntry::RawBytes {
            inline_hidden: false,
            bytes,
            class: RawEntryClass::DiffBlock,
            ..
        } = entry
        else {
            return None;
        };
        let id = marked_diff_block_id(bytes)?;
        resolver.full_for_marker(id.value()).map(<[u8]>::to_vec)
    }

    fn diff_for_entry(&self, entry: &TranscriptEntry) -> Option<Vec<u8>> {
        if let Some(full) = self.full_diff_for_entry(entry) {
            return Some(full);
        }
        let TranscriptEntry::RawBytes {
            inline_hidden: false,
            bytes,
            class: RawEntryClass::DiffBlock,
            ..
        } = entry
        else {
            return None;
        };
        Some(marked_diff_content(bytes).unwrap_or(bytes).to_vec())
    }

    fn append_deferred_command_range(
        &mut self,
        output: &mut Vec<u8>,
        detail: &ToolDetailRecord,
        start_record: usize,
        end_record: usize,
    ) -> bool {
        if start_record >= end_record {
            return true;
        }
        if let Some(mut stored) = stored_result_for_detail(detail) {
            stored.start_record = start_record;
            stored.end_record = Some(end_record);
            stored.retained_command_fallback = Some(Vec::new());
            self.sync_output(output);
            self.builder.append_stored_result(stored);
            return true;
        }
        if let Some(result) = detail.result.as_deref()
            && append_inline_command_result_range(
                output,
                self.builder.styles(),
                result,
                self.columns,
                start_record,
                end_record,
            )
        {
            return true;
        }
        append_permanent_command_unavailable(output, self.builder.styles());
        true
    }

    fn append_deferred_command_gap(
        &mut self,
        output: &mut Vec<u8>,
        detail: &ToolDetailRecord,
        block: &CommandOutputBlock,
        start_record: usize,
        end_record: usize,
    ) -> bool {
        let mut cursor = start_record;
        let mut ends_with_newline = true;
        while cursor < end_record {
            if let Some(range) = pruned_range_covering_record(block, cursor) {
                cursor = range.end_record.min(end_record);
                continue;
            }
            let next = next_pruned_range_start(block, cursor, end_record).unwrap_or(end_record);
            ends_with_newline = self.append_deferred_command_range(output, detail, cursor, next);
            cursor = next;
        }
        ends_with_newline
    }

    fn append_open_ended_stored_command_tail(
        &mut self,
        output: &mut Vec<u8>,
        mut stored: StoredResult,
        start_record: usize,
    ) {
        stored.start_record = start_record;
        stored.end_record = None;
        stored.retained_command_fallback = Some(Vec::new());
        self.sync_output(output);
        self.builder.append_stored_result(stored);
    }

    fn append_command_block_at_entry(&mut self, output: &mut Vec<u8>, block_index: usize, entry_id: u32) -> bool {
        let block = &self.source_index.command_blocks[block_index];
        let detail = self.source_index.detail_for_command_block(block_index);
        let active_partial = detail.is_some_and(|value| is_active_partial_command(value, block));
        let terminal_source = detail.is_some_and(|value| {
            !active_partial && (stored_result_for_detail(value).is_some() || value.result.is_some())
        });
        let stored_terminal_source = detail
            .filter(|_| !active_partial)
            .and_then(terminal_stored_command_source);
        let mut ends_with_newline = false;
        if terminal_source {
            for range in block.pruned_ranges.clone() {
                if range.anchor_entry_id == entry_id {
                    ends_with_newline = self.append_deferred_command_range(
                        output,
                        detail.expect("terminal source has detail"),
                        range.start_record,
                        range.end_record,
                    );
                }
            }
        }
        let stable_count = stable_command_record_count(block);
        for line_index in 0..stable_count {
            let line = &block.lines[line_index];
            if !line.visible || command_line_entry_id(block, line_index) != Some(entry_id) {
                continue;
            }
            let prior_ordinal = if line_index == 0 {
                0
            } else {
                command_line_record_ordinal(block, line_index - 1).saturating_add(1)
            };
            let ordinal = command_line_record_ordinal(block, line_index);
            if ordinal < prior_ordinal {
                self.error.set(Some(ProjectionError::CommandProjectionOrdinalMismatch));
                return ends_with_newline;
            }
            if terminal_source && ordinal > prior_ordinal {
                let _ = self.append_deferred_command_gap(
                    output,
                    detail.expect("terminal source has detail"),
                    block,
                    prior_ordinal,
                    ordinal,
                );
            }
            let rendered =
                render_command_output_record_with_primary_gutter(self.builder.styles(), &line.text, self.columns);
            ends_with_newline = rendered.ends_with(b"\n");
            output.extend_from_slice(&rendered);
        }
        let Some(anchor_entry_id) = command_deferred_anchor_entry_id(block) else {
            return ends_with_newline;
        };
        if anchor_entry_id != entry_id || self.emitted_command_blocks[block_index] {
            return ends_with_newline;
        }
        self.emitted_command_blocks[block_index] = true;
        if let Some(detail) = detail {
            if active_partial {
                write_secondary_rail_line(
                    output,
                    self.builder.styles(),
                    b" \xe2\x80\xa6 full output available when command finishes",
                );
                ends_with_newline = true;
            } else {
                if block.retention_overflow {
                    let suffix_start = represented_command_record_end(block, stable_count);
                    if suffix_start < block.total_lines {
                        ends_with_newline =
                            self.append_deferred_command_gap(output, detail, block, suffix_start, block.total_lines);
                    }
                }
                if let Some(stored) = stored_terminal_source {
                    self.append_open_ended_stored_command_tail(output, stored, block.total_lines);
                    ends_with_newline = true;
                }
            }
            if let Some(presentation) = detail.command_process_presentation {
                append_command_process_presentation(output, self.builder.styles(), presentation, self.columns);
                ends_with_newline = true;
            }
        }
        ends_with_newline
    }

    fn append_detail_content(
        &mut self,
        output: &mut Vec<u8>,
        detail: &ToolDetailRecord,
    ) -> Result<FullDetailAppend, BuildCheckpointError> {
        let owned_block_index = self.source_index.command_block_index_for_detail(detail);
        let command_block_index =
            owned_block_index.filter(|&index| self.source_index.command_blocks[index].can_reconstruct_entries());
        let deferred_command_source = owned_block_index.is_some_and(|index| {
            let block = &self.source_index.command_blocks[index];
            (block.can_reconstruct_entries() || block.retention_overflow)
                && command_deferred_anchor_entry_id(block)
                    .is_some_and(|entry_id| transcript_has_entry(self.entries, entry_id))
        });
        let full_diff_covers_arguments = self.full_diff_resolver.is_some_and(|resolver| {
            detail
                .lifecycle_id
                .as_ref()
                .is_some_and(|id| resolver.has_full_for_lifecycle(id))
                || detail_has_adjacent_full_diff(self.entries, detail.entry_id, resolver)
        });
        let mut semantic_arguments = Vec::new();
        if self.depth == DetailDepth::Full && !full_diff_covers_arguments {
            semantic_arguments =
                render_full_semantic_arguments(self.entries, detail, self.builder.styles(), self.columns);
            build_checkpoint::tick(self.checkpoint.borrow_mut().as_deref_mut())?;
        }
        let authoritative_stored = stored_result_for_detail(detail);
        let review_stored = review_stored_result_for_detail(detail);
        let active_partial = owned_block_index
            .is_some_and(|index| is_active_partial_command(detail, &self.source_index.command_blocks[index]));
        let stored_result = if self.depth == DetailDepth::Review && review_stored.is_some() {
            review_stored
        } else if deferred_command_source || (self.depth == DetailDepth::Review && owned_block_index.is_some()) {
            None
        } else {
            authoritative_stored
        };
        let has_stored_result = stored_result.is_some();
        if semantic_arguments.is_empty()
            && stored_result.is_none()
            && detail.result.is_none()
            && command_block_index.is_none()
            && !active_partial
            && !deferred_command_source
        {
            return Ok(FullDetailAppend::default());
        }

        output.push(b'\n');
        let mut ends_with_newline = !semantic_arguments.is_empty();
        output.extend_from_slice(&semantic_arguments);
        if let Some(mut stored) = stored_result {
            stored.detail_depth = self.depth;
            stored.line_prefix = "│  ".as_bytes().to_vec();
            if self.depth == DetailDepth::Review && (detail.is_captured_command() || owned_block_index.is_some()) {
                stored.retained_command_fallback = Some(bounded_review_command_fallback(
                    detail,
                    self.source_index.command_blocks,
                    owned_block_index,
                    self.builder.styles(),
                    self.columns,
                    self.checkpoint.borrow_mut().as_deref_mut(),
                )?);
                stored.retained_command_fallback_is_bounded_review = true;
            } else if detail.is_captured_command() && stored.kind == StoredResultKind::CommandReplay {
                stored.retained_command_fallback = Some(degraded_inline_command_fallback(
                    self.entries,
                    detail,
                    self.source_index.command_blocks,
                    owned_block_index,
                    self.builder.styles(),
                    self.columns,
                ));
            } else if let Some(index) = owned_block_index {
                let block = &self.source_index.command_blocks[index];
                let mut fallback = Vec::new();
                if block.can_reconstruct_entries() {
                    append_command_block(&mut fallback, block, self.builder.styles(), self.columns);
                } else {
                    append_retained_command_entries(&mut fallback, self.entries, block);
                }
                stored.retained_command_fallback = Some(fallback);
            }
            ends_with_newline = stored.kind != StoredResultKind::ToolResult;
            self.sync_output(output);
            self.builder.append_stored_result(stored);
        } else if deferred_command_source {
            if self.depth == DetailDepth::Review {
                let index = owned_block_index.expect("deferred source has a block");
                let _ = append_review_command_block(
                    output,
                    &self.source_index.command_blocks[index],
                    self.builder.styles(),
                    self.columns,
                    active_partial,
                );
                if active_partial {
                    write_secondary_rail_line(
                        output,
                        self.builder.styles(),
                        b" \xe2\x80\xa6 full output available when command finishes",
                    );
                }
            }
            ends_with_newline = true;
        } else if active_partial {
            let index = owned_block_index.expect("active command has a block");
            if self.depth == DetailDepth::Review {
                append_review_command_block(
                    output,
                    &self.source_index.command_blocks[index],
                    self.builder.styles(),
                    self.columns,
                    true,
                );
                write_secondary_rail_line(
                    output,
                    self.builder.styles(),
                    b" \xe2\x80\xa6 full output available when command finishes",
                );
            } else {
                append_stable_active_command_prefix(
                    output,
                    &self.source_index.command_blocks[index],
                    self.builder.styles(),
                    self.columns,
                );
            }
            ends_with_newline = true;
        } else if let Some(result) = detail.result.as_deref() {
            if detail.is_captured_command() {
                let mut rendered = Vec::new();
                let parsed = append_inline_command_result(&mut rendered, self.builder.styles(), result, self.columns);
                if !parsed {
                    if let Some(index) = command_block_index {
                        if self.depth == DetailDepth::Review {
                            append_review_command_block(
                                &mut rendered,
                                &self.source_index.command_blocks[index],
                                self.builder.styles(),
                                self.columns,
                                false,
                            );
                        } else {
                            append_command_block(
                                &mut rendered,
                                &self.source_index.command_blocks[index],
                                self.builder.styles(),
                                self.columns,
                            );
                        }
                    } else {
                        append_terminal_safe_tool_output_interruptible(
                            &mut rendered,
                            self.builder.styles(),
                            content_for_display(result).as_bytes(),
                            self.columns,
                            self.checkpoint.borrow_mut().as_deref_mut(),
                        )?;
                    }
                }
                if self.depth == DetailDepth::Review && (parsed || command_block_index.is_none()) {
                    let _ = append_review_lines(output, &rendered, self.builder.styles());
                } else {
                    output.extend_from_slice(&rendered);
                }
            } else if self.depth == DetailDepth::Review {
                let _ = append_review_terminal_safe_interruptible(
                    output,
                    content_for_display(result).as_bytes(),
                    self.builder.styles(),
                    self.columns,
                    self.checkpoint.borrow_mut().as_deref_mut(),
                )?;
            } else {
                append_terminal_safe_tool_output_interruptible(
                    output,
                    self.builder.styles(),
                    content_for_display(result).as_bytes(),
                    self.columns,
                    self.checkpoint.borrow_mut().as_deref_mut(),
                )?;
            }
            ends_with_newline = true;
        }
        if !deferred_command_source
            && !has_stored_result
            && detail.result.is_none()
            && !active_partial
            && let Some(index) = command_block_index
        {
            ends_with_newline = if self.depth == DetailDepth::Review {
                append_review_command_block(
                    output,
                    &self.source_index.command_blocks[index],
                    self.builder.styles(),
                    self.columns,
                    false,
                )
            } else {
                append_command_block(
                    output,
                    &self.source_index.command_blocks[index],
                    self.builder.styles(),
                    self.columns,
                )
            };
        }
        if !deferred_command_source && let Some(presentation) = detail.command_process_presentation {
            append_command_process_presentation(output, self.builder.styles(), presentation, self.columns);
            ends_with_newline = true;
        }
        Ok(FullDetailAppend {
            attached: true,
            ends_with_newline,
        })
    }

    fn metadata_created_at_ms(&self, entry: &TranscriptEntry) -> i64 {
        if let TranscriptEntry::RawBytes {
            class: RawEntryClass::ToolStatus,
            id,
            ..
        } = entry
            && let Some(detail) = self.source_index.detail_for_entry(*id)
            && detail.created_at_ms > 0
        {
            return detail.created_at_ms;
        }
        entry.created_at_ms()
    }
}

fn terminal_stored_command_source(detail: &ToolDetailRecord) -> Option<StoredResult> {
    let stored = stored_result_for_detail(detail)?;
    (stored.kind != StoredResultKind::ToolResult && !stored.handle.is_empty()).then_some(stored)
}

impl<F> FullPresentationSink for ProjectionComposeContext<'_, '_, F>
where
    F: FnMut() -> bool,
{
    fn skip_entry(&self, entry: &TranscriptEntry, index: usize) -> bool {
        self.entry_index.set(index);
        if self.error.get().is_none()
            && let Err(error) = build_checkpoint::tick(self.checkpoint.borrow_mut().as_deref_mut())
        {
            self.error.set(Some(ProjectionError::InputPending(error)));
        }
        if self.error.get().is_some() {
            return true;
        }
        if matches!(self.entry_action(), ProjectionAction::Hide) {
            return true;
        }
        if self.depth == DetailDepth::Review
            && matches!(
                entry,
                TranscriptEntry::RawBytes {
                    inline_hidden: false,
                    class: RawEntryClass::CommandOutput,
                    ..
                }
            )
        {
            return true;
        }
        if self.depth == DetailDepth::Review && self.source_index.command_source_owned(entry.id()) {
            return true;
        }
        if self
            .source_index
            .renderable_command_block_index_for_entry(entry.id())
            .is_some()
        {
            return false;
        }
        self.source_index.command_source_owned(entry.id())
    }

    fn override_entry(&mut self, entry: &TranscriptEntry) -> Option<(TranscriptBlockKind, Vec<u8>)> {
        if let Some(diff) = self.diff_for_entry(entry) {
            return Some((
                TranscriptBlockKind::DiffBlock,
                if self.depth == DetailDepth::Review {
                    render_review_diff_lines(&diff, self.builder.styles(), self.columns)
                } else {
                    transcript_blocks::reflow_diff_block(&diff, self.columns)
                },
            ));
        }
        if let Some(index) = self.source_index.renderable_command_block_index_for_entry(entry.id()) {
            let mut output = Vec::new();
            self.append_command_block_at_entry(&mut output, index, entry.id());
            return Some((TranscriptBlockKind::CommandOutput, output));
        }
        match self.entry_action() {
            ProjectionAction::Override { kind, bytes, .. } => Some((*kind, bytes.clone())),
            ProjectionAction::Keep | ProjectionAction::Hide => None,
        }
    }

    fn before_entry(&mut self, entry_id: u32, output: &mut Vec<u8>) {
        self.sync_output(output);
        self.builder.mark_entry(entry_id);
        let entry = &self.entries[self.entry_index.get()];
        debug_assert_eq!(entry.id(), entry_id);
        if let Some(kind) = metadata_kind(entry) {
            let mut header_buf = [0u8; 80];
            if let Some(header) = format_header(&mut header_buf, self.metadata_created_at_ms(entry), kind) {
                output.extend_from_slice(self.builder.styles().dim_style);
                output.extend_from_slice(b"  ");
                output.extend_from_slice(header.as_bytes());
                output.extend_from_slice(self.builder.styles().reset_style);
                output.push(b'\n');
            }
        }
        if self.anchor_entry_id == Some(entry_id) {
            self.builder.mark_anchor();
        }
    }

    fn append_detail(&mut self, entry_id: u32, output: &mut Vec<u8>) -> FullDetailAppend {
        let Some(detail) = self.source_index.detail_for_entry(entry_id) else {
            return FullDetailAppend::default();
        };
        match self.append_detail_content(output, detail) {
            Ok(appended) => appended,
            Err(error) => {
                self.error.set(Some(ProjectionError::InputPending(error)));
                FullDetailAppend::default()
            }
        }
    }
}

/// Builds a full-depth transcript projection.
#[must_use]
pub fn build_projection(
    entries: &[TranscriptEntry],
    details: &[ToolDetailRecord],
    command_blocks: &[CommandOutputBlock],
    styles: Styles<'_>,
    columns: u16,
    anchor_entry_id: Option<u32>,
) -> Projection {
    build_projection_for_depth_with_diff_resolver_interruptible::<fn() -> bool>(
        ProjectionBuild {
            entries,
            details,
            command_blocks,
            styles,
            columns,
            anchor_entry_id,
            depth: DetailDepth::Full,
            full_diff_resolver: None,
        },
        None,
    )
    .expect("no checkpoint can report pending input")
}

fn metadata_kind(entry: &TranscriptEntry) -> Option<FullTranscriptMetadataKind> {
    match entry {
        TranscriptEntry::UserTurn { turn, .. } => {
            let trimmed = turn.text.trim_start_matches([' ', '\t', '\r', '\n']);
            if trimmed.starts_with("/issue") {
                Some(FullTranscriptMetadataKind::Issue)
            } else {
                Some(FullTranscriptMetadataKind::Prompt)
            }
        }
        TranscriptEntry::AssistantTurn { .. } => Some(FullTranscriptMetadataKind::Response),
        TranscriptEntry::SemanticNotice { tone, .. } => {
            if *tone == trogonai_harness_types::NoticeTone::Error {
                Some(FullTranscriptMetadataKind::ErrorNotice)
            } else {
                Some(FullTranscriptMetadataKind::Notice)
            }
        }
        TranscriptEntry::RawBytes { class, .. } => match class {
            RawEntryClass::ToolStatus => Some(FullTranscriptMetadataKind::Tool),
            RawEntryClass::SubagentStatus => Some(FullTranscriptMetadataKind::Task),
            RawEntryClass::TurnSummary => Some(FullTranscriptMetadataKind::Usage),
            RawEntryClass::Welcome
            | RawEntryClass::CommandOutput
            | RawEntryClass::DiffBlock
            | RawEntryClass::QuestionResolution
            | RawEntryClass::TurnCancellation
            | RawEntryClass::UnknownRaw => None,
        },
        TranscriptEntry::AssistantTable { .. }
        | TranscriptEntry::AssistantCodeBlock { .. }
        | TranscriptEntry::AssistantThematicRule { .. } => None,
    }
}

/// Builds a full-depth projection with retained full-diff resolution.
#[must_use]
pub fn build_projection_with_diff_resolver(
    entries: &[TranscriptEntry],
    details: &[ToolDetailRecord],
    command_blocks: &[CommandOutputBlock],
    styles: Styles<'_>,
    columns: u16,
    anchor_entry_id: Option<u32>,
    full_diff_resolver: Option<&dyn FullDiffResolver>,
) -> Projection {
    build_projection_for_depth_with_diff_resolver_interruptible::<fn() -> bool>(
        ProjectionBuild {
            entries,
            details,
            command_blocks,
            styles,
            columns,
            anchor_entry_id,
            depth: DetailDepth::Full,
            full_diff_resolver,
        },
        None,
    )
    .expect("no checkpoint can report pending input")
}

/// Inputs shared by projection composition entry points.
#[derive(Clone, Copy)]
pub struct ProjectionBuild<'a> {
    /// Retained transcript entries.
    pub entries: &'a [TranscriptEntry],
    /// Expanded tool details.
    pub details: &'a [ToolDetailRecord],
    /// Retained command output blocks.
    pub command_blocks: &'a [CommandOutputBlock],
    /// Active transcript styles.
    pub styles: Styles<'a>,
    /// Projection width.
    pub columns: u16,
    /// Optional viewport anchor entry.
    pub anchor_entry_id: Option<u32>,
    /// Requested detail depth.
    pub depth: DetailDepth,
    /// Optional retained full-diff resolver.
    pub full_diff_resolver: Option<&'a dyn FullDiffResolver>,
}

/// Builds a depth-specific projection while polling for pending input.
pub fn build_projection_for_depth_with_diff_resolver_interruptible<F>(
    build: ProjectionBuild<'_>,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Projection, ProjectionError>
where
    F: FnMut() -> bool,
{
    let group_projection = tool_group_projection::build_expanded_styled_interruptible(
        build.entries,
        build.details,
        build.columns,
        SummaryStyle {
            marker_style: b"",
            text_style: build.styles.dim_style,
            reset_style: build.styles.reset_style,
        },
        build.styles,
        checkpoint.as_deref_mut(),
    )?;
    build_projection_for_depth_with_entry_actions_interruptible(build, &group_projection.entry_actions, checkpoint)
}

/// Composes a projection from entry-aligned rendering decisions.
pub fn build_projection_for_depth_with_entry_actions_interruptible<F>(
    build: ProjectionBuild<'_>,
    entry_actions: &[ProjectionAction],
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Projection, ProjectionError>
where
    F: FnMut() -> bool,
{
    assert_eq!(entry_actions.len(), build.entries.len());
    let source_index = ProjectionSourceIndex::build_interruptible(
        build.details,
        build.command_blocks,
        None::<&mut BuildCheckpoint<fn() -> bool>>,
    )?;
    let mut context = ProjectionComposeContext {
        builder: ProjectionBuilder::new(build.styles, build.columns),
        entries: build.entries,
        source_index,
        entry_actions,
        depth: build.depth,
        anchor_entry_id: build.anchor_entry_id,
        emitted_command_blocks: vec![false; build.command_blocks.len()],
        full_diff_resolver: build.full_diff_resolver,
        columns: build.columns,
        entry_index: Cell::new(0),
        checkpoint: RefCell::new(checkpoint),
        error: Cell::new(None),
    };
    let mut output = Vec::new();
    transcript_blocks::render_entries_for_full_presentation_interruptible(
        build.entries,
        build.columns,
        build.styles,
        &mut context,
        &mut output,
        None::<&mut BuildCheckpoint<fn() -> bool>>,
    )?;
    if let Some(error) = context.error.get() {
        return Err(error);
    }
    context.sync_output(&mut output);
    Ok(context.builder.finish())
}

#[cfg(test)]
mod tests;
