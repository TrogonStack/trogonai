//! Retained transcript mutation and bounded cache storage.
//!
//! Rust keeps the owned state together and exposes paint/reconciliation requests as data for
//! the surface runtime to consume.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::retired_settings::PresentationMode;
use crate::transcript_entry_log::{AssistantSegmentsMut, entry_retained_bytes};
use thiserror::Error;
use trogonai_harness_text::markdown_payload::{CodeBlockPayload, TablePayload};
use trogonai_harness_text::theme::Theme;
use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_types::{SemanticNotice, ToolLifecycleId, UserTurn};

use crate::command_output_runtime::{self, CommandOutputBlock, CommandOutputRuntime, CommandOutputRuntimeError};
use crate::source_preparation::{self, TranscriptPreparationSource, TranscriptPreparationState};
use crate::transcript_blocks::{AssistantTurnSegments, RawEntryClass, Styles, ToolDetailRecord, TranscriptEntry};
use crate::user_message_card::UserMessageCard;
use crate::visual_layout::SkillTokenSpan;

/// How an authoritative source replacement affects a committed visual epoch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptSourceRewriteMode {
    /// Rebase when the old source cannot be preserved.
    Strict,
    /// Keep an anchor that still refers to the same visual epoch.
    PreserveSameEpoch,
}

/// Replacement for one lifecycle-owned entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LifecycleEntryUpdate {
    /// Stable transcript entry identity.
    pub entry_id: u32,
    /// New rendered bytes.
    pub bytes: Vec<u8>,
}

/// Paint invalidation emitted by a store mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptPaintRequest {
    /// No repaint is pending.
    None,
    /// Repaint the complete transcript.
    All,
    /// Repaint beginning at an entry.
    From(u32),
}

/// Failure to mutate retained transcript state.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum TranscriptStoreError {
    /// A lifecycle entry disappeared before an atomic update committed.
    #[error("lifecycle transcript entry is missing")]
    MissingLifecycleTranscriptEntry,
    /// An immutable historical entry was presented for lifecycle replacement.
    #[error("lifecycle transcript entry is not pinned")]
    MissingLifecycleTranscriptPin,
    /// An immutable semantic notice was presented for replacement.
    #[error("semantic notice is not pending replacement")]
    MissingNoticeReplacementPin,
    /// Structured command output rejected the mutation.
    #[error(transparent)]
    CommandOutput(#[from] CommandOutputRuntimeError),
}

/// Retained transcript identities kept during a structured retention pass.
pub type EntryIdSet = HashSet<u32>;

/// Prefix bytes removed from one entry during structured retention.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetentionPrefixTrim {
    /// Entry whose prefix was trimmed.
    pub entry_id: u32,
    /// Bytes removed from the entry prefix.
    pub bytes: usize,
}

struct CommandOutputLineLocation {
    block_index: usize,
    line_index: usize,
    open: bool,
}

type CommandOutputBlockIndex = HashMap<u32, usize>;

/// Owned transcript state shared by mutation and source-preparation passes.
#[derive(Debug)]
pub struct TranscriptStore {
    /// Structured command-output and retained entry state.
    pub command: CommandOutputRuntime<'static>,
    /// Bounded byte cache used by normal-buffer painting.
    pub transcript: Vec<u8>,
    /// Width used for the latest cache rebuild.
    pub last_rendered_cols: u16,
    /// Whether the cache begins at the authoritative source origin.
    pub transcript_cache_origin_untrimmed: bool,
    /// Maximum cache size.
    pub max_transcript_bytes: usize,
    /// Maximum retained semantic and command-output bytes.
    pub max_retained_transcript_bytes: usize,
    /// Whether the final cached line may be replaced.
    pub replaceable_last_line: bool,
    /// Byte offset of the replaceable suffix.
    pub replaceable_start: usize,
    /// First row occupied by the replaceable suffix.
    pub replaceable_row: u16,
    /// One-based cursor row.
    pub cursor_row: u16,
    /// One-based cursor column.
    pub cursor_col: u16,
    /// First owned terminal row.
    pub owned_top_row: u16,
    /// Current transcript presentation mode.
    pub presentation_mode: PresentationMode,
    /// Whether grouped tool calls hide their child rows.
    pub collapse_tool_calls: bool,
    /// Pending repaint.
    pub paint_request: TranscriptPaintRequest,
    /// Latest requested source reconciliation.
    pub reconciliation: Option<(TranscriptSourceRewriteMode, &'static str)>,
    /// Complete resume flow awaiting delayed publication.
    pub pending_resume_source: Option<TranscriptPreparationSource>,
    /// Prefix trims collected during the current authoritative mutation.
    pub retention_prefix_trims: Option<Vec<RetentionPrefixTrim>>,
    /// State observed when the last full retention pass finished.
    ///
    /// A pass started from the same state, with retained bytes within the cap,
    /// has nothing to prune, coalesce or trim, so it can return immediately.
    pub(crate) settled_retention: Option<RetentionCheckpoint>,
}

#[cfg(test)]
thread_local! {
    /// Full retention passes run on this thread, so tests can bound the work.
    static FULL_RETENTION_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The inputs a structured retention pass depends on, other than byte size.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RetentionCheckpoint {
    reshape_generation: u64,
    trim_generation: u64,
    cap: usize,
    block_structure: u64,
}

impl Default for TranscriptStore {
    fn default() -> Self {
        Self {
            command: CommandOutputRuntime::default(),
            transcript: Vec::new(),
            last_rendered_cols: 80,
            transcript_cache_origin_untrimmed: true,
            max_transcript_bytes: usize::MAX,
            max_retained_transcript_bytes: usize::MAX,
            replaceable_last_line: false,
            replaceable_start: 0,
            replaceable_row: 1,
            cursor_row: 1,
            cursor_col: 1,
            owned_top_row: 1,
            presentation_mode: PresentationMode::Legacy,
            collapse_tool_calls: false,
            paint_request: TranscriptPaintRequest::None,
            reconciliation: None,
            pending_resume_source: None,
            retention_prefix_trims: None,
            settled_retention: None,
        }
    }
}

impl Clone for TranscriptStore {
    fn clone(&self) -> Self {
        let mut command = CommandOutputRuntime::default();
        command.command_output_blocks = self.command.command_output_blocks.clone();
        command.folded_command_blocks = self.command.folded_command_blocks.clone();
        command.command_output_display = self.command.command_output_display;
        command.command_output_render = self.command.command_output_render;
        command.entries = self.command.entries.clone();
        command.tool_details = self.command.tool_details.clone();
        command.next_entry_id = self.command.next_entry_id;
        command.max_retained_transcript_bytes = self.command.max_retained_transcript_bytes;
        command.columns = self.command.columns;
        command.created_at_ms = self.command.created_at_ms;
        command.dirty_entry_id = self.command.dirty_entry_id;
        command.transcript_dirty = self.command.transcript_dirty;
        command.retention_trim_generation = self.command.retention_trim_generation;
        Self {
            command,
            transcript: self.transcript.clone(),
            last_rendered_cols: self.last_rendered_cols,
            transcript_cache_origin_untrimmed: self.transcript_cache_origin_untrimmed,
            max_transcript_bytes: self.max_transcript_bytes,
            max_retained_transcript_bytes: self.max_retained_transcript_bytes,
            replaceable_last_line: self.replaceable_last_line,
            replaceable_start: self.replaceable_start,
            replaceable_row: self.replaceable_row,
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
            owned_top_row: self.owned_top_row,
            presentation_mode: self.presentation_mode,
            collapse_tool_calls: self.collapse_tool_calls,
            paint_request: self.paint_request,
            reconciliation: self.reconciliation,
            pending_resume_source: self.pending_resume_source.clone(),
            retention_prefix_trims: self.retention_prefix_trims.clone(),
            settled_retention: self.settled_retention,
        }
    }
}

impl TranscriptPreparationState for TranscriptStore {
    fn entries(&self) -> &[TranscriptEntry] {
        &self.command.entries
    }

    fn tool_details(&self) -> &[ToolDetailRecord] {
        &self.command.tool_details
    }

    fn command_output_blocks(&self) -> &[command_output_runtime::CommandOutputBlock] {
        &self.command.command_output_blocks
    }

    fn folded_command_blocks(&self) -> &[command_output_runtime::FoldedCommandBlock] {
        &self.command.folded_command_blocks
    }

    fn transcript_bytes(&self) -> &[u8] {
        &self.transcript
    }

    fn columns(&self) -> u16 {
        self.columns()
    }

    fn command_output_render_policy(&self) -> command_output_runtime::CommandOutputRenderPolicy<'_> {
        self.command.command_output_render
    }

    fn presentation_mode(&self) -> PresentationMode {
        self.presentation_mode
    }

    fn collapse_tool_calls(&self) -> bool {
        self.collapse_tool_calls
    }

    fn cursor_row(&self) -> u16 {
        self.cursor_row
    }

    fn cursor_col(&self) -> u16 {
        self.cursor_col
    }

    fn replaceable_row(&self) -> u16 {
        self.replaceable_row
    }

    fn replaceable_last_line(&self) -> bool {
        self.replaceable_last_line
    }

    fn replaceable_start(&self) -> usize {
        self.replaceable_start
    }

    fn max_transcript_bytes(&self) -> usize {
        self.max_transcript_bytes
    }

    fn transcript_cache_origin_untrimmed(&self) -> bool {
        self.transcript_cache_origin_untrimmed
    }
}

impl TranscriptStore {
    /// Builds an empty store with explicit byte limits and injected time.
    #[must_use]
    pub fn new(max_transcript_bytes: usize, max_retained_transcript_bytes: usize) -> Self {
        Self {
            max_transcript_bytes,
            max_retained_transcript_bytes,
            ..Self::default()
        }
    }

    /// Width used to materialize and wrap the retained transcript.
    #[must_use]
    pub fn columns(&self) -> u16 {
        if self.command.columns == 0 {
            80
        } else {
            self.command.columns
        }
    }

    /// Reserves the fixed paint cache backing.
    pub fn init_backing(&mut self) {
        self.ensure_paint_reservation();
    }

    /// Ensures the cache can hold its configured maximum where representable.
    pub fn ensure_paint_reservation(&mut self) {
        if self.max_transcript_bytes != usize::MAX {
            self.transcript
                .reserve(self.max_transcript_bytes.saturating_sub(self.transcript.capacity()));
        }
    }

    /// Installs a bounded suffix of rendered bytes.
    pub fn rebuild_transcript_from_rendered(&mut self, bytes: &[u8]) {
        let start = capped_tail_start(bytes, self.max_transcript_bytes);
        self.transcript.clear();
        self.transcript.extend_from_slice(&bytes[start..]);
        self.transcript_cache_origin_untrimmed = start == 0;
        self.last_rendered_cols = self.columns();
    }

    /// Rebuilds the cache from retained entries.
    pub fn rebuild_transcript_cache_from_entries(&mut self) {
        self.rebuild_transcript_cache_from_entries_mode(TranscriptSourceRewriteMode::Strict);
    }

    /// Rebuilds after an in-epoch structured rewrite.
    pub fn rebuild_transcript_cache_after_structured_rewrite(&mut self) {
        self.rebuild_transcript_cache_from_entries_mode(TranscriptSourceRewriteMode::PreserveSameEpoch);
    }

    fn rebuild_transcript_cache_from_entries_mode(&mut self, mode: TranscriptSourceRewriteMode) {
        let bytes = crate::transcript_blocks::render_entries_to_bytes(
            &self.command.entries,
            self.columns(),
            self.command.command_output_render.styles,
        );
        self.rebuild_transcript_from_rendered(&bytes);
        self.refresh_replaceable_state();
        self.reconciliation = Some((mode, "structured_rewrite"));
    }

    /// Uses the complete detached source for anchor reconciliation.
    pub fn reconcile_detached_install_source(&mut self, source: &[u8]) {
        self.reconciliation = Some((TranscriptSourceRewriteMode::Strict, "resume_projection_install"));
        let _ = source;
    }

    /// Returns the complete resume flow awaiting delayed publication.
    #[must_use]
    pub fn pending_resume_flow(&self) -> &[u8] {
        self.pending_resume_source
            .as_ref()
            .map_or(&[], |source| source.bytes.as_slice())
    }

    /// Recomputes the cursor from the compact transcript cache.
    pub fn recompute_cursor_from_transcript(&mut self) {
        self.recompute_cursor();
    }

    /// Marks the retained transcript cache as stale.
    pub fn mark_transcript_content_dirty(&mut self) {
        self.command.transcript_dirty = true;
        self.request_paint(TranscriptPaintRequest::All);
    }

    /// Returns bytes retained by semantic entries and command blocks.
    #[must_use]
    pub fn retained_structured_bytes(&self) -> usize {
        // The entry total is maintained by `EntryLog`, so this stays O(blocks)
        // rather than O(entries) on every retention check.
        self.command
            .entries
            .retained_bytes()
            .saturating_add(
                self.command
                    .folded_command_blocks
                    .iter()
                    .map(command_output_runtime::folded_block_retained_bytes)
                    .sum::<usize>(),
            )
            .saturating_add(
                self.command
                    .command_output_blocks
                    .iter()
                    .map(command_output_runtime::command_output_block_retained_bytes)
                    .sum::<usize>(),
            )
    }

    /// Returns the trailing replaceable raw entry.
    #[must_use]
    pub fn replaceable_entry_id(&self) -> Option<u32> {
        if !self.replaceable_last_line {
            return None;
        }
        match self.command.entries.last() {
            Some(TranscriptEntry::RawBytes { id, .. }) => Some(*id),
            _ => None,
        }
    }

    /// Returns whether an entry is lifecycle-pinned.
    #[must_use]
    pub fn is_lifecycle_pinned(&self, entry_id: u32) -> bool {
        self.command.entries.iter().any(|entry| {
            matches!(
                entry,
                TranscriptEntry::RawBytes {
                    id,
                    inline_hidden: false,
                    lifecycle_pinned: true,
                    ..
                } if *id == entry_id
            )
        })
    }

    /// Returns a tool-status label without trailing CR/LF bytes.
    #[must_use]
    pub fn tool_status_entry_label(&self, entry_id: u32) -> Option<&[u8]> {
        self.command.entries.iter().find_map(|entry| match entry {
            TranscriptEntry::RawBytes { id, bytes, .. } if *id == entry_id => {
                let end = bytes
                    .iter()
                    .rposition(|byte| *byte != b'\r' && *byte != b'\n')
                    .map_or(0, |index| index + 1);
                Some(&bytes[..end])
            }
            _ => None,
        })
    }

    /// Counts lifecycle-pinned entries.
    #[must_use]
    pub fn lifecycle_pin_count(&self) -> usize {
        self.command
            .entries
            .iter()
            .filter(|entry| {
                matches!(
                    entry,
                    TranscriptEntry::RawBytes {
                        inline_hidden: false,
                        lifecycle_pinned: true,
                        ..
                    }
                )
            })
            .count()
    }

    /// Applies the structured byte cap.
    pub fn enforce_structured_retention(&mut self, protected_id: Option<u32>) {
        let _ = self.enforce_structured_retention_and_report(protected_id);
    }

    /// Applies the structured byte cap and reports whether state changed.
    pub fn enforce_structured_retention_and_report(&mut self, protected_id: Option<u32>) -> bool {
        self.enforce_structured_retention_with_trims(protected_id, None)
    }

    pub(crate) fn enforce_structured_retention_with_trims(
        &mut self,
        protected_id: Option<u32>,
        prefix_trims: Option<&mut Vec<RetentionPrefixTrim>>,
    ) -> bool {
        self.command.max_retained_transcript_bytes = self.max_retained_transcript_bytes;
        let checkpoint = self.retention_checkpoint();
        if self.settled_retention == Some(checkpoint) && self.within_retention_cap() {
            #[cfg(test)]
            self.assert_skipped_retention_changes_nothing(protected_id);
            return false;
        }
        let changed = self.run_structured_retention_pass(protected_id, prefix_trims);
        self.settled_retention = Some(self.retention_checkpoint());
        changed
    }

    /// Captures what a retention pass depends on, in time proportional to the
    /// number of command blocks and tool details rather than to the entries.
    fn retention_checkpoint(&self) -> RetentionCheckpoint {
        let mut hasher = std::collections::hash_map::DefaultHasher::default();
        self.command.command_output_display.open_command_block.hash(&mut hasher);
        for block in &self.command.command_output_blocks {
            (block.entry_id, block.lines.is_empty(), block.pruned_ranges.len()).hash(&mut hasher);
        }
        for block in &self.command.folded_command_blocks {
            block.summary_entry_id.hash(&mut hasher);
        }
        for detail in &self.command.tool_details {
            (detail.entry_id, &detail.lifecycle_id, detail.command_output_entry_id).hash(&mut hasher);
        }
        RetentionCheckpoint {
            reshape_generation: self.command.entries.reshape_generation(),
            trim_generation: self.command.retention_trim_generation,
            cap: self.max_retained_transcript_bytes,
            block_structure: hasher.finish(),
        }
    }

    fn within_retention_cap(&self) -> bool {
        let cap = self.max_retained_transcript_bytes;
        cap == usize::MAX || self.retained_structured_bytes() <= cap
    }

    /// Where an over-cap pass evicts down to. Stopping exactly at the cap would
    /// leave the next append over it again and run another full pass, so a
    /// pass that has to evict frees a slack below the cap and the following
    /// appends skip the pass until that slack is used up. Caps too small to
    /// leave a useful slack keep evicting exactly to the cap.
    fn retention_eviction_target(&self) -> usize {
        let cap = self.max_retained_transcript_bytes;
        if cap == usize::MAX || self.retained_structured_bytes() <= cap {
            return cap;
        }
        let slack = cap / RETENTION_LOW_WATER_DIVISOR;
        if slack < RETENTION_MIN_SLACK_BYTES {
            return cap;
        }
        cap - slack
    }

    /// Proves, in tests, that skipping a pass is unobservable: the full pass on
    /// a copy must report no change and leave the retained state identical.
    #[cfg(test)]
    fn assert_skipped_retention_changes_nothing(&self, protected_id: Option<u32>) {
        let mut full = self.clone();
        let counted = FULL_RETENTION_PASSES.with(std::cell::Cell::get);
        let changed = full.run_structured_retention_pass(protected_id, None);
        FULL_RETENTION_PASSES.with(|passes| passes.set(counted));
        assert!(!changed, "a skipped retention pass would have changed the transcript");
        assert_eq!(full.command.entries, self.command.entries);
        assert_eq!(full.command.tool_details, self.command.tool_details);
        assert_eq!(
            format!("{:?}", full.command.command_output_blocks),
            format!("{:?}", self.command.command_output_blocks)
        );
        assert_eq!(
            format!("{:?}", full.command.folded_command_blocks),
            format!("{:?}", self.command.folded_command_blocks)
        );
    }

    fn run_structured_retention_pass(
        &mut self,
        protected_id: Option<u32>,
        prefix_trims: Option<&mut Vec<RetentionPrefixTrim>>,
    ) -> bool {
        #[cfg(test)]
        FULL_RETENTION_PASSES.with(|passes| passes.set(passes.get() + 1));
        let cap = self.max_retained_transcript_bytes;
        let eviction_target = self.retention_eviction_target();
        let mut entry_ids = self.rebuild_entry_id_set();
        let mut changed = self.prune_orphaned_folded_command_blocks(&entry_ids);
        if self.prune_orphaned_command_output_blocks(&mut entry_ids) {
            changed = true;
        }
        if self.coalesce_command_output_pruned_ranges() {
            changed = true;
            entry_ids = self.rebuild_entry_id_set();
        }
        let mut total = self.retained_structured_bytes();

        if total > cap && self.trim_command_output_lines_to_budget(cap, true) {
            changed = true;
            total = self.retained_structured_bytes();
        }

        if total > cap {
            let mut protected_entry_ids = self.build_protected_entry_id_set(protected_id);
            let mut command_output_block_index = self.build_command_output_block_index();
            let mut prune_scan_index = 0;

            while total > eviction_target {
                let prune_index =
                    self.command.entries[prune_scan_index..]
                        .iter()
                        .enumerate()
                        .find_map(|(offset, entry)| {
                            let i = prune_scan_index + offset;
                            if !entry_ids.contains(&entry.id()) {
                                return None;
                            }
                            if protected_entry_ids.contains(&entry.id()) {
                                return None;
                            }
                            if self
                                .command_output_line_location(&command_output_block_index, entry.id())
                                .is_some_and(|location| location.open)
                            {
                                return None;
                            }
                            Some(i)
                        });
                let Some(index) = prune_index else {
                    break;
                };
                prune_scan_index = index;
                let entry_id = self.command.entries[index].id();
                if let Some(location) = self.command_output_line_location(&command_output_block_index, entry_id) {
                    let block_bytes_before = command_output_runtime::command_output_block_retained_bytes(
                        &self.command.command_output_blocks[location.block_index],
                    );
                    let entry_bytes_before = entry_retained_bytes(&self.command.entries[index]);
                    if command_output_runtime::trim_retained_command_output_line(
                        &mut self.command,
                        location.block_index,
                        location.line_index,
                    ) {
                        changed = true;
                        protected_entry_ids.insert(entry_id);
                        command_output_block_index.remove(&entry_id);
                        let block_bytes_after = command_output_runtime::command_output_block_retained_bytes(
                            &self.command.command_output_blocks[location.block_index],
                        );
                        let entry_bytes_after = self.raw_entry_index(entry_id).map_or(0, |entry_index| {
                            entry_retained_bytes(&self.command.entries[entry_index])
                        });
                        let before = block_bytes_before.saturating_add(entry_bytes_before);
                        let after = block_bytes_after.saturating_add(entry_bytes_after);
                        if before >= after {
                            total = total.saturating_sub(before - after);
                        } else {
                            total = total.saturating_add(after - before);
                        }
                        continue;
                    }
                }

                let entry_bytes = entry_retained_bytes(&self.command.entries[index]);
                entry_ids.remove(&entry_id);
                changed = true;
                total = total.saturating_sub(entry_bytes);
            }
        }

        if changed {
            self.compact_entries_to_retained_set(&entry_ids);
            if self.coalesce_command_output_pruned_ranges() {
                entry_ids = self.rebuild_entry_id_set();
            }
            let _ = self.prune_orphaned_folded_command_blocks(&entry_ids);
            let _ = self.prune_orphaned_command_output_blocks(&mut entry_ids);
            total = self.retained_structured_bytes();
        }

        if total > cap && self.trim_folded_command_lines_to_budget(cap) {
            changed = true;
            total = self.retained_structured_bytes();
        }

        if total > cap && self.trim_command_output_lines_to_budget(cap, false) {
            changed = true;
            total = self.retained_structured_bytes();
        }

        if changed {
            let _ = command_output_runtime::sync_command_output_block_entries(&mut self.command);
            total = self.retained_structured_bytes();
        }

        if total > cap && self.trim_command_output_lines_to_budget(cap, false) {
            changed = true;
            let _ = command_output_runtime::sync_command_output_block_entries(&mut self.command);
            total = self.retained_structured_bytes();
        }

        if total > cap && self.trim_protected_entries_to_budget(cap, protected_id, prefix_trims) {
            changed = true;
        }

        if !changed {
            return false;
        }
        self.prune_tool_details_for_retained_entries();
        self.refresh_folded_command_summary_indices();
        self.rebuild_transcript_cache_from_entries();
        self.request_paint(TranscriptPaintRequest::All);
        true
    }

    pub(crate) fn rebuild_entry_id_set(&self) -> EntryIdSet {
        self.command.entries.iter().map(TranscriptEntry::id).collect()
    }

    pub(crate) fn compact_entries_to_retained_set(&mut self, retained_entry_ids: &EntryIdSet) {
        self.command
            .entries
            .retain(|entry| retained_entry_ids.contains(&entry.id()));
    }

    fn protected_previous_user_turn_id(&self, protected_id: u32) -> Option<u32> {
        let index = self.command.entries.index_of(protected_id)?;
        if !matches!(self.command.entries[index], TranscriptEntry::AssistantTurn { .. }) || index == 0 {
            return None;
        }
        match &self.command.entries[index - 1] {
            TranscriptEntry::UserTurn { id, .. } => Some(*id),
            _ => None,
        }
    }

    fn is_protected_entry(&self, entry_id: u32, protected_id: Option<u32>) -> bool {
        if self.is_lifecycle_pinned(entry_id) {
            return true;
        }
        if self
            .command
            .command_output_blocks
            .iter()
            .any(|block| command_output_runtime::is_pruned_range_anchor(block, entry_id))
        {
            return true;
        }
        if let Some(id) = protected_id {
            if entry_id == id {
                return true;
            }
            if self.protected_previous_user_turn_id(id) == Some(entry_id) {
                return true;
            }
        }
        self.replaceable_entry_id() == Some(entry_id)
    }

    fn build_protected_entry_id_set(&self, protected_id: Option<u32>) -> EntryIdSet {
        let mut ids = EntryIdSet::default();
        for entry in &self.command.entries {
            if matches!(
                entry,
                TranscriptEntry::RawBytes {
                    inline_hidden: false,
                    lifecycle_pinned: true,
                    ..
                }
            ) {
                ids.insert(entry.id());
            }
        }
        for block in &self.command.command_output_blocks {
            ids.extend(block.pruned_ranges.iter().map(|range| range.anchor_entry_id));
        }
        if let Some(id) = protected_id {
            ids.insert(id);
            if let Some(user_id) = self.protected_previous_user_turn_id(id) {
                ids.insert(user_id);
            }
        }
        if let Some(id) = self.replaceable_entry_id() {
            ids.insert(id);
        }
        ids
    }

    fn prune_orphaned_folded_command_blocks(&mut self, entry_ids: &EntryIdSet) -> bool {
        let mut changed = false;
        let mut i = 0;
        while i < self.command.folded_command_blocks.len() {
            if let Some(id) = self.command.folded_command_blocks[i].summary_entry_id
                && !entry_ids.contains(&id)
            {
                command_output_runtime::remove_folded_command_block(&mut self.command, i);
                changed = true;
                continue;
            }
            i += 1;
        }
        changed
    }

    fn first_existing_command_output_source_entry_id(
        entry_ids: &EntryIdSet,
        block: &CommandOutputBlock,
    ) -> Option<u32> {
        block
            .pruned_ranges
            .iter()
            .map(|range| range.anchor_entry_id)
            .chain(block.source_entry_ids.iter().copied())
            .find(|entry_id| entry_ids.contains(entry_id))
    }

    fn retarget_command_output_details(&mut self, old_entry_id: u32, new_entry_id: u32) {
        for detail in &mut self.command.tool_details {
            if detail.command_output_entry_id == Some(old_entry_id) {
                detail.command_output_entry_id = Some(new_entry_id);
            }
        }
    }

    fn command_output_block_has_detail(&self, block: &CommandOutputBlock) -> bool {
        self.command.tool_details.iter().any(|detail| {
            detail
                .command_output_entry_id
                .is_some_and(|entry_id| command_output_runtime::command_block_owns_entry(block, entry_id))
                || (detail.lifecycle_id.is_some()
                    && block.lifecycle_id.is_some()
                    && command_output_runtime::same_lifecycle_id(
                        detail.lifecycle_id.as_ref(),
                        block.lifecycle_id.as_ref(),
                    ))
        })
    }

    fn remove_pruned_range_anchor_entries(&mut self, block: &CommandOutputBlock, entry_ids: &mut EntryIdSet) {
        let anchors: Vec<u32> = self
            .command
            .entries
            .iter()
            .map(TranscriptEntry::id)
            .filter(|entry_id| command_output_runtime::is_pruned_range_anchor(block, *entry_id))
            .collect();
        self.command.entries.retain(|entry| !anchors.contains(&entry.id()));
        for entry_id in anchors {
            entry_ids.remove(&entry_id);
        }
    }

    fn prune_orphaned_command_output_blocks(&mut self, entry_ids: &mut EntryIdSet) -> bool {
        let mut changed = false;
        let mut i = 0;
        while i < self.command.command_output_blocks.len() {
            if self.command.command_output_display.open_command_block == Some(i) {
                i += 1;
                continue;
            }

            let empty_pruned = self.command.command_output_blocks[i].lines.is_empty()
                && !self.command.command_output_blocks[i].pruned_ranges.is_empty()
                && !self.command_output_block_has_detail(&self.command.command_output_blocks[i]);
            if empty_pruned {
                let block = self.command.command_output_blocks[i].clone();
                self.remove_pruned_range_anchor_entries(&block, entry_ids);
                command_output_runtime::remove_command_output_block(&mut self.command, i);
                changed = true;
                continue;
            }

            let entry_id = self.command.command_output_blocks[i].entry_id;
            if let Some(id) = entry_id {
                if !entry_ids.contains(&id) {
                    if let Some(replacement) = Self::first_existing_command_output_source_entry_id(
                        entry_ids,
                        &self.command.command_output_blocks[i],
                    ) {
                        self.command.command_output_blocks[i].entry_id = Some(replacement);
                        self.retarget_command_output_details(id, replacement);
                        changed = true;
                        i += 1;
                        continue;
                    }
                    command_output_runtime::remove_command_output_block(&mut self.command, i);
                    changed = true;
                    continue;
                }
            } else if let Some(replacement) =
                Self::first_existing_command_output_source_entry_id(entry_ids, &self.command.command_output_blocks[i])
            {
                self.command.command_output_blocks[i].entry_id = Some(replacement);
                changed = true;
                i += 1;
                continue;
            } else {
                command_output_runtime::remove_command_output_block(&mut self.command, i);
                changed = true;
                continue;
            }
            i += 1;
        }
        changed
    }

    fn coalesce_command_output_pruned_ranges(&mut self) -> bool {
        let mut changed = false;
        for block_index in 0..self.command.command_output_blocks.len() {
            if command_output_runtime::coalesce_command_output_pruned_ranges(&mut self.command, block_index) {
                changed = true;
            }
        }
        changed
    }

    fn trim_folded_command_lines_to_budget(&mut self, cap: usize) -> bool {
        let mut changed = false;
        let mut total = self.retained_structured_bytes();
        if total <= cap {
            return false;
        }
        for block in &mut self.command.folded_command_blocks {
            while !block.lines.is_empty() && total > cap {
                let line = block.lines.remove(0);
                total = total.saturating_sub(line.text.len());
                changed = true;
            }
            if total <= cap {
                break;
            }
        }
        changed
    }

    fn trim_command_output_lines_to_budget(&mut self, cap: usize, only_count_only_blocks: bool) -> bool {
        let mut changed = false;
        let mut total = self.retained_structured_bytes();
        if total <= cap {
            return false;
        }
        let mut block_index = 0;
        while block_index < self.command.command_output_blocks.len() && total > cap {
            if only_count_only_blocks
                && self.command.command_output_blocks[block_index].total_lines
                    <= self.command.command_output_blocks[block_index].lines.len()
            {
                block_index += 1;
                continue;
            }
            while !self.command.command_output_blocks[block_index].lines.is_empty() && total > cap {
                let line_index = self.command.command_output_blocks[block_index].lines.len() - 1;
                if !command_output_runtime::trim_retained_command_output_line(
                    &mut self.command,
                    block_index,
                    line_index,
                ) {
                    break;
                }
                total = self.retained_structured_bytes();
                changed = true;
            }
            block_index += 1;
        }
        changed
    }

    fn build_command_output_block_index(&self) -> CommandOutputBlockIndex {
        let mut index = CommandOutputBlockIndex::new();
        for (block_index, block) in self.command.command_output_blocks.iter().enumerate() {
            for line in &block.lines {
                if let Some(entry_id) = line.entry_id {
                    index.insert(entry_id, block_index);
                }
            }
        }
        index
    }

    fn command_output_line_location(
        &self,
        block_index: &CommandOutputBlockIndex,
        entry_id: u32,
    ) -> Option<CommandOutputLineLocation> {
        let index = *block_index.get(&entry_id)?;
        let block = self.command.command_output_blocks.get(index)?;
        let line_index = block.lines.iter().position(|line| line.entry_id == Some(entry_id))?;
        Some(CommandOutputLineLocation {
            block_index: index,
            line_index,
            open: block.line_is_open(line_index),
        })
    }

    fn trim_protected_entries_to_budget(
        &mut self,
        cap: usize,
        protected_id: Option<u32>,
        mut prefix_trims: Option<&mut Vec<RetentionPrefixTrim>>,
    ) -> bool {
        let mut changed = false;
        let mut total = self.retained_structured_bytes();
        while total > cap {
            let excess = total - cap;
            let candidate = self.command.entries.iter().position(|entry| {
                let entry_id = entry.id();
                self.is_protected_entry(entry_id, protected_id)
                    && !self.is_lifecycle_pinned(entry_id)
                    && matches!(
                        entry,
                        TranscriptEntry::RawBytes { .. } | TranscriptEntry::AssistantTurn { .. }
                    )
                    && entry_retained_bytes(entry) > 0
            });
            let Some(index) = candidate else {
                break;
            };
            let before = entry_retained_bytes(&self.command.entries[index]);
            let entry_id = self.command.entries[index].id();
            let Some(removed_bytes) = self.command.entries.update(index, |entry| {
                trim_entry_retained_bytes(entry, before.saturating_sub(excess))
            }) else {
                break;
            };
            if let Some(trims) = prefix_trims.as_deref_mut() {
                trims.push(RetentionPrefixTrim {
                    entry_id,
                    bytes: removed_bytes,
                });
            }
            let after = entry_retained_bytes(&self.command.entries[index]);
            total = total.saturating_sub(before - after);
            changed = true;
        }
        changed
    }

    fn prune_tool_details_for_retained_entries(&mut self) {
        let entries = &self.command.entries;
        self.command
            .tool_details
            .retain(|detail| entries.contains_id(detail.entry_id));
    }

    fn reserve_new_command_output_admission(&mut self, reservation: usize) -> bool {
        let cap = self.max_retained_transcript_bytes;
        let target = cap.saturating_sub(reservation);
        if self.retained_structured_bytes() <= target {
            return false;
        }
        self.max_retained_transcript_bytes = target;
        self.command.max_retained_transcript_bytes = target;
        let changed = self.enforce_structured_retention_and_report(None);
        self.max_retained_transcript_bytes = cap;
        self.command.max_retained_transcript_bytes = cap;
        changed
    }

    fn retention_planning_required(&self, entry_id: u32, replacement_len: usize) -> bool {
        let Some(index) = self.raw_entry_index(entry_id) else {
            return false;
        };
        let TranscriptEntry::RawBytes { bytes, .. } = &self.command.entries[index] else {
            return false;
        };
        let projected = self
            .retained_structured_bytes()
            .saturating_sub(bytes.len())
            .saturating_add(replacement_len);
        if projected <= self.max_retained_transcript_bytes {
            return false;
        }
        if !self.command.folded_command_blocks.is_empty() || !self.command.command_output_blocks.is_empty() {
            return true;
        }
        self.command
            .entries
            .iter()
            .any(|entry| !self.is_protected_entry(entry.id(), Some(entry_id)))
    }

    /// Refreshes folded-summary positions through the shared preparation pass.
    pub fn refresh_folded_command_summary_indices(&mut self) {
        // Preparing the source renders every entry; with nothing to refresh it
        // would be the bulk of each retention pass for no result.
        if self.command.folded_command_blocks.is_empty() {
            return;
        }
        let indices = source_preparation::prepare_transcript_source(self, None).folded_summary_indices;
        for (block, index) in self.command.folded_command_blocks.iter_mut().zip(indices) {
            block.summary_transcript_index = index;
        }
    }

    /// Clears all transcript-owned presentation state.
    pub fn clear_transcript(&mut self) {
        self.transcript.clear();
        self.command.entries.clear();
        self.command.tool_details.clear();
        self.command.full_detail_records.clear();
        self.command.folded_command_blocks.clear();
        self.command.command_output_blocks.clear();
        self.command.command_output_display = Default::default();
        self.command.dirty_entry_id = None;
        self.command.transcript_dirty = false;
        self.cursor_row = self.owned_top_row;
        self.cursor_col = 1;
        self.replaceable_last_line = false;
        self.replaceable_start = 0;
        self.transcript_cache_origin_untrimmed = false;
        self.pending_resume_source = None;
        self.request_paint(TranscriptPaintRequest::All);
    }

    /// Starts a new visual epoch while preserving lifecycle pins.
    pub fn reset_visual_epoch(&mut self, welcome: &[u8]) {
        assert!(!welcome.is_empty());
        let mut entries = vec![TranscriptEntry::RawBytes {
            id: self.next_entry_id(),
            created_at_ms: self.command.created_at_ms,
            inline_hidden: false,
            bytes: welcome.to_vec(),
            class: RawEntryClass::Welcome,
            lifecycle_pinned: false,
        }];
        entries.extend(
            self.command
                .entries
                .iter()
                .filter(|entry| {
                    matches!(
                        entry,
                        TranscriptEntry::RawBytes {
                            inline_hidden: false,
                            lifecycle_pinned: true,
                            ..
                        }
                    )
                })
                .cloned(),
        );
        self.command.next_entry_id = self.command.next_entry_id.wrapping_add(1);
        self.command.entries.replace_all(entries);
        self.command.folded_command_blocks.clear();
        self.command.command_output_blocks.clear();
        self.command.command_output_display = Default::default();
        self.replaceable_last_line = false;
        self.rebuild_transcript_cache_from_entries();
        self.request_paint(TranscriptPaintRequest::All);
    }

    /// Appends and pins a tool-status entry atomically.
    pub fn append_pinned_tool_status_atomic(&mut self, text: &[u8]) -> u32 {
        assert!(!text.is_empty());
        let id = self.append_raw_bytes_entry_classified(text, RawEntryClass::ToolStatus);
        self.command.entries.update_last(|entry| {
            if let TranscriptEntry::RawBytes { lifecycle_pinned, .. } = entry {
                *lifecycle_pinned = true;
            }
        });
        self.enforce_structured_retention(Some(id));
        self.rebuild_transcript_cache_from_entries();
        id
    }

    /// Appends a semantic notice.
    pub fn append_semantic_notice_atomic(&mut self, notice: SemanticNotice) -> u32 {
        self.append_semantic_notice(notice, false)
    }

    /// Appends a semantic notice that its producer may replace.
    pub fn append_replaceable_semantic_notice_atomic(&mut self, notice: SemanticNotice) -> u32 {
        self.append_semantic_notice(notice, true)
    }

    fn append_semantic_notice(&mut self, notice: SemanticNotice, pending: bool) -> u32 {
        assert!(!notice.body.is_empty());
        let id = self.take_next_entry_id();
        self.command.entries.push(TranscriptEntry::SemanticNotice {
            id,
            created_at_ms: self.command.created_at_ms,
            inline_hidden: false,
            topic: notice.topic,
            tone: notice.tone,
            body: notice.body,
            visibility: notice.visibility,
            pending_replacement: pending,
        });
        self.enforce_structured_retention(Some(id));
        self.rebuild_transcript_cache_from_entries();
        id
    }

    /// Replaces a producer-pinned semantic notice.
    pub fn replace_semantic_notice_atomic(
        &mut self,
        entry_id: u32,
        notice: SemanticNotice,
    ) -> Result<bool, TranscriptStoreError> {
        let Some(index) = self
            .command
            .entries
            .iter()
            .position(|entry| matches!(entry, TranscriptEntry::SemanticNotice { id, .. } if *id == entry_id))
        else {
            return Ok(false);
        };
        let created_at_ms = match &self.command.entries[index] {
            TranscriptEntry::SemanticNotice {
                created_at_ms,
                inline_hidden: false,
                pending_replacement: true,
                ..
            } => *created_at_ms,
            TranscriptEntry::SemanticNotice { .. } => {
                return Err(TranscriptStoreError::MissingNoticeReplacementPin);
            }
            _ => unreachable!("index selected semantic notice"),
        };
        self.command.entries.replace(
            index,
            TranscriptEntry::SemanticNotice {
                id: entry_id,
                created_at_ms,
                inline_hidden: false,
                topic: notice.topic,
                tone: notice.tone,
                body: notice.body,
                visibility: notice.visibility,
                pending_replacement: false,
            },
        );
        self.enforce_structured_retention(Some(entry_id));
        self.rebuild_transcript_cache_from_entries();
        Ok(true)
    }

    /// Appends recorded raw transcript bytes.
    pub fn write_recorded_transcript_classified_atomic(&mut self, text: &[u8], class: RawEntryClass) -> u32 {
        let id = self.append_raw_transcript_entry_classified(text, class);
        self.enforce_structured_retention(Some(id));
        id
    }

    /// Applies one recorded command-output chunk using the shared runtime.
    pub fn write_recorded_command_output_chunk_atomic(
        &mut self,
        styles: Styles<'static>,
        lifecycle_id: Option<&ToolLifecycleId>,
        stream: Stream,
        text: &[u8],
    ) -> Result<Option<u32>, TranscriptStoreError> {
        let mut retention_changed = false;
        if self.command.command_output_display.open_command_block.is_none() {
            retention_changed =
                self.reserve_new_command_output_admission(command_output_runtime::command_output_admission_bytes(text));
        }
        let id = command_output_runtime::write_command_output_chunk_uncommitted(
            &mut self.command,
            styles,
            lifecycle_id,
            stream,
            text,
            true,
        )?;
        command_output_runtime::sync_command_output_block_entries(&mut self.command);
        retention_changed = self.enforce_structured_retention_and_report(id) || retention_changed;
        self.rebuild_command_output_transcript_cache();
        if retention_changed {
            self.reconciliation = Some((
                TranscriptSourceRewriteMode::Strict,
                "atomic_recorded_command_output_append",
            ));
        }
        Ok(id)
    }

    /// Seals the current command-output summary.
    pub fn flush_recorded_command_output_summary_atomic(
        &mut self,
        styles: Styles<'static>,
        lifecycle_id: Option<&ToolLifecycleId>,
    ) -> Result<(), TranscriptStoreError> {
        command_output_runtime::flush_command_output_summary_uncommitted(
            &mut self.command,
            styles,
            lifecycle_id,
            true,
        )?;
        let retention_changed = self.enforce_structured_retention_and_report(None);
        self.rebuild_command_output_transcript_cache();
        if retention_changed {
            self.reconciliation = Some((
                TranscriptSourceRewriteMode::Strict,
                "atomic_recorded_command_output_consolidation",
            ));
        }
        Ok(())
    }

    fn rebuild_command_output_transcript_cache(&mut self) {
        let rendered = source_preparation::render_compact_transcript_bytes(self);
        self.rebuild_transcript_from_rendered(&rendered);
    }

    /// Replaces one pinned status entry.
    pub fn replace_pinned_tool_status_atomic(
        &mut self,
        entry_id: u32,
        new_bytes: &[u8],
    ) -> Result<bool, TranscriptStoreError> {
        self.replace_pinned_tool_status(entry_id, new_bytes, false)
    }

    /// Replaces one pinned status and moves it to the end.
    pub fn replace_pinned_tool_status_at_end_atomic(
        &mut self,
        entry_id: u32,
        new_bytes: &[u8],
    ) -> Result<bool, TranscriptStoreError> {
        self.replace_pinned_tool_status(entry_id, new_bytes, true)
    }

    fn replace_pinned_tool_status(
        &mut self,
        entry_id: u32,
        new_bytes: &[u8],
        place_at_end: bool,
    ) -> Result<bool, TranscriptStoreError> {
        let Some(index) = self.raw_entry_index(entry_id) else {
            return Ok(false);
        };
        if !self.is_lifecycle_pinned(entry_id) {
            return Err(TranscriptStoreError::MissingLifecycleTranscriptPin);
        }
        let previous_entries = self.command.entries.to_vec();
        self.command.entries.update(index, |entry| {
            if let TranscriptEntry::RawBytes { bytes, class, .. } = entry {
                *bytes = new_bytes.to_vec();
                *class = RawEntryClass::ToolStatus;
            }
        });
        if place_at_end && index + 1 < self.command.entries.len() {
            let entry = self.command.entries.remove(index);
            self.command.entries.push(entry);
        }
        if place_at_end || self.retention_planning_required(entry_id, new_bytes.len()) {
            self.enforce_structured_retention(Some(entry_id));
        }
        self.rebuild_transcript_cache_after_structured_rewrite();
        let rewritten_entry_ids = HashSet::from([entry_id]);
        let source_preserved =
            entries_preserve_source_except(&previous_entries, &self.command.entries, &rewritten_entry_ids);
        if !source_preserved {
            self.reconciliation = Some((TranscriptSourceRewriteMode::Strict, "structured_rewrite_with_retention"));
        }
        let request = if source_preserved {
            TranscriptPaintRequest::From(entry_id)
        } else {
            TranscriptPaintRequest::All
        };
        self.request_paint(request);
        Ok(true)
    }

    /// Replaces several pinned lifecycle statuses as one mutation.
    pub fn replace_pinned_tool_statuses_atomic(
        &mut self,
        updates: &[LifecycleEntryUpdate],
        additional_tool_detail_capacity: usize,
    ) -> Result<(), TranscriptStoreError> {
        self.command.tool_details.reserve(additional_tool_detail_capacity);
        let mut shadow = self.clone();
        for update in updates {
            if !shadow.replace_pinned_tool_status_atomic(update.entry_id, &update.bytes)? {
                return Err(TranscriptStoreError::MissingLifecycleTranscriptEntry);
            }
        }
        shadow.reconciliation = Some((TranscriptSourceRewriteMode::Strict, "lifecycle_statuses_replacement"));
        *self = shadow;
        Ok(())
    }

    /// Replaces statuses while preserving a same-epoch normal-buffer anchor.
    pub fn replace_pinned_tool_statuses_preserving_normal_buffer_anchor_atomic(
        &mut self,
        updates: &[LifecycleEntryUpdate],
        additional_tool_detail_capacity: usize,
    ) -> Result<(), TranscriptStoreError> {
        let previous_entries = self.command.entries.to_vec();
        self.replace_pinned_tool_statuses_atomic(updates, additional_tool_detail_capacity)?;
        let updated_entry_ids = updates.iter().map(|update| update.entry_id).collect::<HashSet<_>>();
        self.reconciliation = Some((
            if entries_preserve_source_except(&previous_entries, &self.command.entries, &updated_entry_ids) {
                TranscriptSourceRewriteMode::PreserveSameEpoch
            } else {
                TranscriptSourceRewriteMode::Strict
            },
            "lifecycle_statuses_replacement",
        ));
        Ok(())
    }

    /// Releases lifecycle pins atomically.
    pub fn clear_lifecycle_pins_atomic(&mut self, entry_ids: &[u32]) -> Result<(), TranscriptStoreError> {
        let mut shadow = self.clone();
        for entry_id in entry_ids {
            let Some(index) = shadow.raw_entry_index(*entry_id) else {
                return Err(TranscriptStoreError::MissingLifecycleTranscriptEntry);
            };
            match &shadow.command.entries[index] {
                TranscriptEntry::RawBytes {
                    lifecycle_pinned: true, ..
                } => {
                    shadow.command.entries.update(index, |entry| {
                        if let TranscriptEntry::RawBytes { lifecycle_pinned, .. } = entry {
                            *lifecycle_pinned = false;
                        }
                    });
                }
                TranscriptEntry::RawBytes { .. } => {
                    return Err(TranscriptStoreError::MissingLifecycleTranscriptPin);
                }
                _ => unreachable!("raw entry index returned non-raw entry"),
            }
        }
        shadow.enforce_structured_retention(None);
        shadow.rebuild_transcript_cache_after_structured_rewrite();
        *self = shadow;
        Ok(())
    }

    /// Returns a detached owned snapshot.
    #[must_use]
    pub fn clone_detached_presentation_state(&self) -> Self {
        self.clone()
    }

    /// Appends borrowed bytes as an owned raw entry.
    pub fn append_raw_bytes_entry(&mut self, bytes: &[u8]) -> u32 {
        let id = self.append_raw_bytes_entry_classified(bytes, RawEntryClass::UnknownRaw);
        trace_unknown_raw_entry(id, bytes.len(), "appendRawBytesEntry");
        id
    }

    /// Appends an owned raw entry with a semantic class.
    pub fn append_raw_bytes_entry_classified(&mut self, bytes: &[u8], class: RawEntryClass) -> u32 {
        self.append_raw_bytes_entry_classified_at(bytes, class, self.command.created_at_ms)
    }

    /// Appends an owned raw entry with an explicit timestamp.
    pub fn append_raw_bytes_entry_classified_at(
        &mut self,
        bytes: &[u8],
        class: RawEntryClass,
        created_at_ms: i64,
    ) -> u32 {
        let id = self.take_next_entry_id();
        self.command.entries.push(TranscriptEntry::RawBytes {
            id,
            created_at_ms,
            inline_hidden: false,
            bytes: bytes.to_vec(),
            class,
            lifecycle_pinned: false,
        });
        id
    }

    /// Inserts a raw entry after an existing raw entry.
    pub fn insert_raw_bytes_entry_classified_after(
        &mut self,
        after_entry_id: u32,
        bytes: &[u8],
        class: RawEntryClass,
    ) -> Option<u32> {
        let index = self.raw_entry_index(after_entry_id)?;
        Some(self.insert_raw_bytes_entry_classified_at(index + 1, bytes, class))
    }

    /// Inserts a raw entry at a bounded index.
    pub fn insert_raw_bytes_entry_classified_at(&mut self, index: usize, bytes: &[u8], class: RawEntryClass) -> u32 {
        let id = self.take_next_entry_id();
        self.command.entries.insert(
            index.min(self.command.entries.len()),
            TranscriptEntry::RawBytes {
                id,
                created_at_ms: self.command.created_at_ms,
                inline_hidden: false,
                bytes: bytes.to_vec(),
                class,
                lifecycle_pinned: false,
            },
        );
        id
    }

    /// Appends raw text to both cache and retained entries.
    pub fn append_raw_transcript_entry(&mut self, text: &[u8]) -> u32 {
        let id = self.append_raw_transcript_entry_classified(text, RawEntryClass::UnknownRaw);
        trace_unknown_raw_entry(id, text.len(), "appendRawTranscriptEntry");
        id
    }

    /// Appends classified text to both cache and retained entries.
    pub fn append_raw_transcript_entry_classified(&mut self, text: &[u8], class: RawEntryClass) -> u32 {
        assert!(!text.is_empty());
        let id = self.append_raw_bytes_entry_classified(text, class);
        self.transcript_cache_origin_untrimmed = false;
        append_capped_within_capacity(
            &mut self.transcript,
            text,
            self.max_transcript_bytes,
            &mut self.replaceable_last_line,
            &mut self.replaceable_start,
        );
        self.replaceable_last_line = false;
        self.advance_cursor(text);
        self.request_paint(TranscriptPaintRequest::From(id));
        self.enforce_structured_retention(Some(id));
        id
    }

    /// Replaces bytes of an existing raw entry.
    pub fn update_raw_bytes_entry(&mut self, entry_id: u32, bytes: &[u8]) -> bool {
        let Some(index) = self.raw_entry_index(entry_id) else {
            return false;
        };
        if let TranscriptEntry::RawBytes {
            inline_hidden: false,
            bytes: retained,
            ..
        } = &mut *self.command.entries.get_mut(index)
        {
            *retained = bytes.to_vec();
        }
        self.rebuild_transcript_cache_from_entries();
        self.replaceable_last_line = index + 1 == self.command.entries.len();
        self.refresh_replaceable_state();
        self.enforce_structured_retention(Some(entry_id));
        self.request_paint(TranscriptPaintRequest::All);
        true
    }

    /// Updates a raw entry's semantic class.
    pub fn set_raw_entry_class(&mut self, entry_id: u32, class: RawEntryClass) -> bool {
        let Some(index) = self.raw_entry_index(entry_id) else {
            return false;
        };
        if let TranscriptEntry::RawBytes {
            inline_hidden: false,
            class: retained,
            ..
        } = &mut *self.command.entries.get_mut(index)
        {
            *retained = class;
        }
        true
    }

    /// Returns a raw entry's semantic class.
    #[must_use]
    pub fn raw_entry_class(&self, entry_id: u32) -> Option<RawEntryClass> {
        self.command.entries.iter().find_map(|entry| match entry {
            TranscriptEntry::RawBytes { id, class, .. } if *id == entry_id => Some(*class),
            _ => None,
        })
    }

    /// Records a user turn and writes its terminal card into the cache.
    pub fn write_user_prompt_card(
        &mut self,
        user: UserTurn,
        has_prior_turns: bool,
        skill_tokens: &[SkillTokenSpan],
    ) -> u32 {
        if !has_prior_turns && self.cursor_col != 1 {
            self.append_raw_transcript_entry_classified(b"\n", RawEntryClass::UnknownRaw);
        }
        let card = UserMessageCard::default().build_user_prompt_card_with_skill_tokens(
            user.text.as_bytes(),
            &user.images,
            self.columns(),
            skill_tokens,
        );
        append_capped_within_capacity(
            &mut self.transcript,
            &card,
            self.max_transcript_bytes,
            &mut self.replaceable_last_line,
            &mut self.replaceable_start,
        );
        self.advance_cursor(&card);
        self.append_user_turn_owned_with_skill_tokens(user, skill_tokens)
    }

    /// Appends a user turn.
    pub fn append_user_turn_owned(&mut self, turn: UserTurn) -> u32 {
        self.append_user_turn_owned_with_skill_tokens(turn, &[])
    }

    /// Appends a user turn and its selected skill spans.
    pub fn append_user_turn_owned_with_skill_tokens(&mut self, turn: UserTurn, skill_tokens: &[SkillTokenSpan]) -> u32 {
        let id = self.take_next_entry_id();
        self.command.entries.push(TranscriptEntry::UserTurn {
            id,
            created_at_ms: self.command.created_at_ms,
            inline_hidden: false,
            turn,
            skill_tokens: skill_tokens.to_vec(),
        });
        self.enforce_structured_retention(Some(id));
        id
    }

    /// Opens an empty assistant turn.
    pub fn append_assistant_turn_entry(&mut self) -> u32 {
        let id = self.take_next_entry_id();
        self.command.entries.push(TranscriptEntry::AssistantTurn {
            id,
            created_at_ms: self.command.created_at_ms,
            inline_hidden: false,
            segments: AssistantTurnSegments::default(),
        });
        self.enforce_structured_retention(Some(id));
        id
    }

    /// Appends a completed assistant table.
    pub fn append_assistant_table_owned(&mut self, table: TablePayload) -> u32 {
        let id = self.take_next_entry_id();
        self.command.entries.push(TranscriptEntry::AssistantTable {
            id,
            created_at_ms: self.command.created_at_ms,
            inline_hidden: false,
            table,
        });
        self.finish_structured_append(id);
        id
    }

    /// Appends a completed assistant code block.
    pub fn append_assistant_code_block_owned(&mut self, block: CodeBlockPayload) -> u32 {
        let id = self.take_next_entry_id();
        self.command.entries.push(TranscriptEntry::AssistantCodeBlock {
            id,
            created_at_ms: self.command.created_at_ms,
            inline_hidden: false,
            block,
        });
        self.finish_structured_append(id);
        id
    }

    /// Appends a completed thematic rule.
    pub fn append_assistant_thematic_rule(&mut self) -> u32 {
        let id = self.take_next_entry_id();
        self.command.entries.push(TranscriptEntry::AssistantThematicRule {
            id,
            created_at_ms: self.command.created_at_ms,
            inline_hidden: false,
        });
        self.finish_structured_append(id);
        id
    }

    fn finish_structured_append(&mut self, id: u32) {
        self.rebuild_transcript_cache_from_entries();
        self.enforce_structured_retention(Some(id));
        self.request_paint(TranscriptPaintRequest::All);
    }

    /// Looks up mutable streamed assistant segments.
    pub fn lookup_assistant_segments(&mut self, id: u32) -> Option<AssistantSegmentsMut<'_>> {
        let index = self.command.entries.index_of(id)?;
        if !matches!(
            self.command.entries[index],
            TranscriptEntry::AssistantTurn {
                inline_hidden: false,
                ..
            }
        ) {
            return None;
        }
        self.command.entries.assistant_segments_mut(index)
    }

    /// Returns mutable segments for a trailing assistant turn.
    pub fn tail_assistant_segments(&mut self) -> Option<AssistantSegmentsMut<'_>> {
        let index = self.command.entries.len().checked_sub(1)?;
        self.command.entries.assistant_segments_mut(index)
    }

    /// Streams bytes into the trailing assistant turn or opens one.
    pub fn stream_assistant_chunk(&mut self, text: &[u8]) -> u32 {
        self.stream_assistant_chunk_with_retention(text).0
    }

    pub(crate) fn stream_assistant_chunk_with_retention(
        &mut self,
        text: &[u8],
    ) -> (u32, bool, Vec<RetentionPrefixTrim>) {
        let id = match self.command.entries.last() {
            Some(entry @ TranscriptEntry::AssistantTurn { .. }) => entry.id(),
            _ => self.append_assistant_turn_entry(),
        };
        if let Some(mut segments) = self.tail_assistant_segments() {
            segments.text.extend_from_slice(text);
        }
        self.transcript_cache_origin_untrimmed = false;
        append_capped_within_capacity(
            &mut self.transcript,
            text,
            self.max_transcript_bytes,
            &mut self.replaceable_last_line,
            &mut self.replaceable_start,
        );
        let mut prefix_trims = Vec::new();
        let retention_changed = self.enforce_structured_retention_with_trims(Some(id), Some(&mut prefix_trims));
        self.request_paint(TranscriptPaintRequest::From(id));
        (id, retention_changed, prefix_trims)
    }

    /// Retints store-owned ANSI theme tokens from one theme's escapes to another's.
    ///
    /// Returns whether a rewrite ran; a flip with no differing escapes leaves the
    /// store untouched.
    pub fn retint_entries_for_theme(&mut self, from: &Theme, to: &Theme) -> bool {
        if from.light == to.light {
            return false;
        }
        let tokens = ThemeRetint::between(from, to);
        if tokens.is_empty() {
            return false;
        }
        self.command.entries.update_all(|entry| match entry {
            TranscriptEntry::RawBytes { bytes, class, .. } if theme_owns_raw_entry(*class) => {
                tokens.rewrite(bytes);
            }
            TranscriptEntry::AssistantTurn { segments, .. } => {
                tokens.rewrite(&mut segments.text);
            }
            TranscriptEntry::RawBytes { .. }
            | TranscriptEntry::SemanticNotice { .. }
            | TranscriptEntry::UserTurn { .. }
            | TranscriptEntry::AssistantTable { .. }
            | TranscriptEntry::AssistantCodeBlock { .. }
            | TranscriptEntry::AssistantThematicRule { .. } => {}
        });
        self.rebuild_transcript_cache_after_structured_rewrite();
        self.request_paint(TranscriptPaintRequest::All);
        true
    }

    /// Appends a replaceable line and advances the logical cursor.
    pub fn append_replaceable_transcript_line(&mut self, text: &[u8]) -> u32 {
        let start_row = self.cursor_row;
        let id = self.append_replaceable_transcript_line_silent(text);
        self.advance_cursor(text);
        self.replaceable_row = start_row;
        self.request_paint(TranscriptPaintRequest::All);
        id
    }

    /// Appends and classifies a replaceable line.
    pub fn append_replaceable_transcript_line_classified(&mut self, text: &[u8], class: RawEntryClass) -> u32 {
        let id = self.append_replaceable_transcript_line(text);
        self.set_raw_entry_class(id, class);
        id
    }

    /// Replaces the trailing line and recomputes cursor position.
    pub fn replace_trailing_transcript_line(&mut self, text: &[u8]) -> bool {
        if !self.replace_trailing_transcript_line_silent(text) {
            return false;
        }
        self.recompute_cursor();
        self.request_paint(TranscriptPaintRequest::All);
        true
    }

    /// Appends a replaceable line without cursor or paint updates.
    pub fn append_replaceable_transcript_line_silent(&mut self, text: &[u8]) -> u32 {
        if text.is_empty() {
            return 0;
        }
        self.transcript_cache_origin_untrimmed = false;
        let appended = append_capped_within_capacity(
            &mut self.transcript,
            text,
            self.max_transcript_bytes,
            &mut self.replaceable_last_line,
            &mut self.replaceable_start,
        );
        self.replaceable_start = self.transcript.len().saturating_sub(appended);
        self.replaceable_last_line = true;
        let id = self.append_raw_bytes_entry(text);
        self.enforce_structured_retention(Some(id));
        id
    }

    /// Appends and classifies a silent replaceable line.
    pub fn append_replaceable_transcript_line_silent_classified(&mut self, text: &[u8], class: RawEntryClass) -> u32 {
        let id = self.append_replaceable_transcript_line_silent(text);
        self.set_raw_entry_class(id, class);
        id
    }

    /// Replaces a silent trailing line.
    pub fn replace_trailing_transcript_line_silent(&mut self, text: &[u8]) -> bool {
        if !self.replaceable_last_line || text.is_empty() || self.replaceable_start > self.transcript.len() {
            return false;
        }
        self.transcript.truncate(self.replaceable_start);
        append_capped_within_capacity(
            &mut self.transcript,
            text,
            self.max_transcript_bytes,
            &mut self.replaceable_last_line,
            &mut self.replaceable_start,
        );
        let protected = self.command.entries.last_mut().and_then(|mut last| {
            if let TranscriptEntry::RawBytes { bytes, id, .. } = &mut *last {
                *bytes = text.to_vec();
                Some(*id)
            } else {
                None
            }
        });
        if let Some(protected) = protected {
            self.enforce_structured_retention(Some(protected));
        }
        self.reconciliation = Some((TranscriptSourceRewriteMode::Strict, "replaceable_tail_replacement"));
        true
    }

    /// Renders a notice into retained or cache-only presentation.
    pub fn write_notice(&mut self, notice: SemanticNotice, record: bool) {
        if notice.body.is_empty() {
            return;
        }
        if record {
            self.append_semantic_notice_atomic(notice);
            return;
        }
        let mut rendered = crate::transcript_blocks::render_semantic_notice(
            &notice.topic,
            notice.tone,
            &notice.body,
            self.command.command_output_render.styles,
            self.columns(),
        );
        rendered.push(b'\n');
        append_capped_within_capacity(
            &mut self.transcript,
            &rendered,
            self.max_transcript_bytes,
            &mut self.replaceable_last_line,
            &mut self.replaceable_start,
        );
    }

    fn raw_entry_index(&self, entry_id: u32) -> Option<usize> {
        self.command.entries.raw_index_of(entry_id)
    }

    fn next_entry_id(&self) -> u32 {
        self.command.next_entry_id
    }

    fn take_next_entry_id(&mut self) -> u32 {
        let id = self.command.next_entry_id;
        self.command.next_entry_id = id.wrapping_add(1);
        id
    }

    fn refresh_replaceable_state(&mut self) {
        if !self.replaceable_last_line {
            return;
        }
        match self.command.entries.last() {
            Some(TranscriptEntry::RawBytes { bytes, .. }) if bytes.len() <= self.transcript.len() => {
                self.replaceable_start = self.transcript.len() - bytes.len();
            }
            _ => {
                self.replaceable_last_line = false;
                self.replaceable_start = 0;
            }
        }
    }

    fn request_paint(&mut self, request: TranscriptPaintRequest) {
        self.paint_request = match (self.paint_request, request) {
            (TranscriptPaintRequest::All, _) | (_, TranscriptPaintRequest::All) => TranscriptPaintRequest::All,
            (TranscriptPaintRequest::From(lhs), TranscriptPaintRequest::From(rhs)) => {
                TranscriptPaintRequest::From(lhs.min(rhs))
            }
            (TranscriptPaintRequest::None, request) => request,
            (request, TranscriptPaintRequest::None) => request,
        };
    }

    fn advance_cursor(&mut self, bytes: &[u8]) {
        for byte in bytes {
            if *byte == b'\n' {
                self.cursor_row = self.cursor_row.saturating_add(1);
                self.cursor_col = 1;
            } else {
                self.cursor_col = self.cursor_col.saturating_add(1);
            }
        }
    }

    fn recompute_cursor(&mut self) {
        self.cursor_row = self.owned_top_row;
        self.cursor_col = 1;
        let bytes = self.transcript.clone();
        self.advance_cursor(&bytes);
    }
}

fn trim_entry_retained_bytes(entry: &mut TranscriptEntry, target: usize) -> Option<usize> {
    let bytes = match entry {
        TranscriptEntry::RawBytes { bytes, .. }
        | TranscriptEntry::AssistantTurn {
            segments: AssistantTurnSegments { text: bytes },
            ..
        } => bytes,
        TranscriptEntry::SemanticNotice { .. }
        | TranscriptEntry::UserTurn { .. }
        | TranscriptEntry::AssistantTable { .. }
        | TranscriptEntry::AssistantCodeBlock { .. }
        | TranscriptEntry::AssistantThematicRule { .. } => return None,
    };
    if bytes.len() <= target {
        return None;
    }
    let start = retained_text_start(bytes, target);
    if start == 0 {
        return None;
    }
    bytes.drain(..start);
    Some(start)
}

/// Returns the suffix start that preserves UTF-8 boundaries after the raw cut.
#[must_use]
pub fn retained_text_start(bytes: &[u8], target: usize) -> usize {
    let mut start = capped_tail_start(bytes, target);
    while start < bytes.len() && bytes[start] & 0xc0 == 0x80 {
        start += 1;
    }
    start
}

#[must_use]
pub(crate) fn entry_id_prefix_preserved(previous: &[u32], next: &[TranscriptEntry]) -> bool {
    previous.len() <= next.len() && previous.iter().zip(next).all(|(before, after)| *before == after.id())
}

fn entries_preserve_source_except(
    previous: &[TranscriptEntry],
    next: &[TranscriptEntry],
    rewritten_entry_ids: &HashSet<u32>,
) -> bool {
    previous.len() <= next.len()
        && previous.iter().zip(next).all(|(before, after)| {
            before.id() == after.id() && (rewritten_entry_ids.contains(&before.id()) || before == after)
        })
}

fn trace_unknown_raw_entry(_entry_id: u32, _bytes_len: usize, _source: &str) {}

fn theme_owns_raw_entry(class: RawEntryClass) -> bool {
    match class {
        RawEntryClass::Welcome
        | RawEntryClass::TurnSummary
        | RawEntryClass::ToolStatus
        | RawEntryClass::DiffBlock
        | RawEntryClass::QuestionResolution
        | RawEntryClass::TurnCancellation
        | RawEntryClass::SubagentStatus => true,
        RawEntryClass::CommandOutput | RawEntryClass::UnknownRaw => false,
    }
}

mod constants;
use constants::{DARK_TO_LIGHT, LIGHT_TO_DARK, RETENTION_LOW_WATER_DIVISOR, RETENTION_MIN_SLACK_BYTES};

/// Escape rewrites between two themes. Builtin flips keep the pinned token tables;
/// any custom theme pairs every slot's old escape with its new one, longest first so
/// combined forms match before their foreground-only equivalents.
struct ThemeRetint(Vec<(Vec<u8>, Vec<u8>)>);

impl ThemeRetint {
    fn between(from: &Theme, to: &Theme) -> Self {
        if is_builtin_theme(from) && is_builtin_theme(to) {
            let pinned: &[(&[u8], &[u8])] = if to.light { &DARK_TO_LIGHT } else { &LIGHT_TO_DARK };
            return Self(pinned.iter().map(|(old, new)| (old.to_vec(), new.to_vec())).collect());
        }
        let mut pairs: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        for (old, new) in from.slot_escapes().into_iter().zip(to.slot_escapes()) {
            if old.is_empty() || old == new || pairs.iter().any(|(seen, _)| seen.as_slice() == old.as_bytes()) {
                continue;
            }
            pairs.push((old.as_bytes().to_vec(), new.as_bytes().to_vec()));
        }
        pairs.sort_by_key(|(old, _)| std::cmp::Reverse(old.len()));
        Self(pairs)
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn rewrite(&self, bytes: &mut Vec<u8>) {
        let mut output = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            if let Some((from, to)) = self.0.iter().find(|(from, _)| bytes[index..].starts_with(from)) {
                output.extend_from_slice(to);
                index += from.len();
            } else {
                output.push(bytes[index]);
                index += 1;
            }
        }
        *bytes = output;
    }
}

fn is_builtin_theme(theme: &Theme) -> bool {
    matches!(theme.name.as_str(), "trogonai-dark" | "trogonai-light")
}

/// Returns the suffix start that prefers a complete line after the raw cut.
#[must_use]
pub fn capped_tail_start(bytes: &[u8], limit: usize) -> usize {
    if limit == 0 {
        return bytes.len();
    }
    if bytes.len() <= limit {
        return 0;
    }
    let raw_cut = bytes.len() - limit;
    bytes[raw_cut..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(raw_cut, |relative| raw_cut + relative + 1)
}

/// Appends bytes while retaining at most `cap` and preserving complete lines.
pub fn append_capped_within_capacity(
    list: &mut Vec<u8>,
    text: &[u8],
    cap: usize,
    replaceable_last_line: &mut bool,
    replaceable_start: &mut usize,
) -> usize {
    if text.len() > cap {
        let start = capped_tail_start(text, cap);
        list.clear();
        *replaceable_last_line = false;
        *replaceable_start = 0;
        list.extend_from_slice(&text[start..]);
        return text.len() - start;
    }
    if list.len() > cap - text.len() {
        let target_len = cap - text.len();
        let bytes_to_cut = list.len() - target_len;
        let cut = list[bytes_to_cut..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes_to_cut, |relative| bytes_to_cut + relative + 1);
        list.drain(..cut);
        if *replaceable_last_line {
            if *replaceable_start >= cut {
                *replaceable_start -= cut;
            } else {
                *replaceable_last_line = false;
                *replaceable_start = 0;
            }
        }
    }
    list.extend_from_slice(text);
    text.len()
}

#[cfg(test)]
mod tests;
