//! Rewrite-publication rebasing for committed transcript projections.

use std::collections::{HashMap, HashSet};

use crate::assistant_wrap;
use crate::build_checkpoint::{self, BuildCheckpoint, BuildCheckpointError};
use crate::retention_rebase::{RetentionEntryRows, RetentionIdentity, RetentionRebase};
use crate::rewrite_publication::{self, preserve_publication_entries};
use crate::source_preparation::{
    TranscriptPreparationSource, TranscriptPreparationState, prepare_transcript_source_interruptible,
};
use crate::transcript_blocks::{LineProvenance, RawEntryClass, TranscriptEntry};
use crate::transcript_store::{EntryIdSet, RetentionPrefixTrim, TranscriptStore};

struct CommittedText {
    bytes: usize,
    index: Option<usize>,
}

struct OwnedRetentionEntryRows {
    entry_id: u32,
    removed_bytes: usize,
    before_rows: Vec<usize>,
    retained_rows: Vec<usize>,
    before_text: Vec<u8>,
    retained_text: Vec<u8>,
    assistant_before: Option<assistant_wrap::RetentionSourceMap>,
    assistant_retained: Option<assistant_wrap::RetentionSourceMap>,
}

/// Host surface required to rebase committed publication projections.
pub trait TranscriptPublicationRebaseHost {
    /// Entries retained in the authoritative store.
    fn entries(&self) -> &[TranscriptEntry];
    /// Whether assistant tail bytes remain writable.
    fn assistant_tail_writable(&self) -> bool;
    /// Column width of the committed inline source.
    fn retention_source_cols(&self) -> Option<u16>;
    /// Captured identity for the committed projection.
    fn committed_retention_identity(&self) -> Option<&crate::retention_rebase::RetentionIdentity>;
    /// Reconstructs the committed retention source.
    fn prepare_committed_retention_source_interruptible<F>(
        &self,
        checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Option<TranscriptPreparationSource>, BuildCheckpointError>
    where
        F: FnMut() -> bool;
    /// History-floor visual offset for the committed projection.
    fn committed_history_visual_offset(&self) -> u32;
    /// Materialized flow limit while recovering a partial commit.
    fn publication_materialized_flow_len(&self) -> Option<usize>;
    /// Whether full transcript owns rendering.
    fn full_transcript_active(&self) -> bool;
    /// Pending resume source blocks publication settlement.
    fn pending_resume_source_active(&self) -> bool;
    /// Applies a retention rebase to committed projection state.
    fn rebase_retained_transcript(&mut self, mapping: &RetentionRebase<'_>, retained_identity: RetentionIdentity);
    /// Store backing authoritative mutations.
    fn store(&self) -> &TranscriptStore;
    /// Mutable store backing authoritative mutations.
    fn store_mut(&mut self) -> &mut TranscriptStore;
}

/// Returns whether an entry may retire from committed publication ownership.
#[must_use]
pub fn finalized_publication_entry(
    host: &impl TranscriptPublicationRebaseHost,
    next: &TranscriptStore,
    entry: &TranscriptEntry,
) -> bool {
    if next.replaceable_entry_id() == Some(entry.id()) {
        return false;
    }
    match entry {
        TranscriptEntry::RawBytes {
            inline_hidden,
            lifecycle_pinned,
            class,
            ..
        } => {
            !inline_hidden
                && !lifecycle_pinned
                && matches!(
                    class,
                    RawEntryClass::TurnSummary
                        | RawEntryClass::DiffBlock
                        | RawEntryClass::QuestionResolution
                        | RawEntryClass::TurnCancellation
                        | RawEntryClass::UnknownRaw
                )
        }
        TranscriptEntry::SemanticNotice {
            inline_hidden,
            pending_replacement,
            ..
        } => !inline_hidden && !pending_replacement,
        TranscriptEntry::AssistantTurn { inline_hidden, id, .. } => {
            !inline_hidden
                && (next.command.entries.is_empty()
                    || next.command.entries.last().map(TranscriptEntry::id) != Some(*id)
                    || !host.assistant_tail_writable())
        }
        TranscriptEntry::UserTurn { inline_hidden, .. } => !inline_hidden,
        TranscriptEntry::AssistantTable { .. }
        | TranscriptEntry::AssistantCodeBlock { .. }
        | TranscriptEntry::AssistantThematicRule { .. } => true,
    }
}

fn entry_line_start(source: &TranscriptPreparationSource, entry_id: u32) -> Option<usize> {
    source
        .line_provenance
        .iter()
        .zip(source.hard_line_starts.iter())
        .find_map(|(line, start)| match line {
            LineProvenance::Entry { entry_id: id, .. } if *id == entry_id => Some(*start),
            _ => None,
        })
}

/// Rebases committed projection state after a structured rewrite.
pub fn rebase_transcript_rewrite<F>(
    host: &mut impl TranscriptPublicationRebaseHost,
    next: &TranscriptStore,
    prefix_trims: &[RetentionPrefixTrim],
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<bool, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    build_checkpoint::poll(checkpoint.as_deref_mut())?;
    let Some(columns) = host.retention_source_cols() else {
        return Ok(false);
    };
    let Some(committed_identity) = host.committed_retention_identity() else {
        return Ok(false);
    };
    if committed_identity.lines.is_empty() {
        return Ok(false);
    }
    let Some(before) = host.prepare_committed_retention_source_interruptible(checkpoint.as_deref_mut())? else {
        return Ok(false);
    };

    build_checkpoint::poll(checkpoint.as_deref_mut())?;
    let mut retained = next.clone();
    retained.last_rendered_cols = columns;

    let mut previous_ids = EntryIdSet::default();
    for line in &committed_identity.lines {
        if let LineProvenance::Entry { entry_id, .. } = line {
            previous_ids.insert(*entry_id);
        }
    }
    let mut committed_texts = HashMap::<u32, CommittedText>::new();
    for extent in &committed_identity.text_extents {
        previous_ids.insert(extent.entry_id);
        committed_texts.insert(
            extent.entry_id,
            CommittedText {
                bytes: extent.bytes,
                index: None,
            },
        );
    }
    for (index, entry) in host.entries().iter().enumerate() {
        if let Some(text) = committed_texts.get_mut(&entry.id()) {
            text.index = Some(index);
        }
    }
    retained.compact_entries_to_retained_set(&previous_ids);

    let removed_by_entry = prefix_trims.iter().fold(HashMap::<u32, usize>::new(), |mut map, trim| {
        *map.entry(trim.entry_id).or_default() += trim.bytes;
        map
    });

    let mut owned_rows = Vec::new();
    for entry_index in 0..retained.command.entries.len() {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        let entry_id = retained.command.entries[entry_index].id();
        let removed = removed_by_entry.get(&entry_id).copied().unwrap_or(0);
        if let TranscriptEntry::RawBytes { bytes, class, .. } = &mut *retained.command.entries.get_mut(entry_index)
            && *class != RawEntryClass::ToolStatus
            && let Some(committed) = committed_texts.get(&entry_id)
            && let Some(old_index) = committed.index
            && let TranscriptEntry::RawBytes { bytes: old_bytes, .. } = &host.entries()[old_index]
        {
            let committed_len = committed.bytes.min(old_bytes.len());
            let slice = &old_bytes[..committed_len];
            *bytes = slice[removed.min(slice.len())..].to_vec();
        }
        if removed > 0
            && let TranscriptEntry::RawBytes { bytes, .. } = &retained.command.entries[entry_index]
            && let Some(committed) = committed_texts.get(&entry_id)
            && let Some(old_index) = committed.index
            && let TranscriptEntry::RawBytes { bytes: old_bytes, .. } = &host.entries()[old_index]
        {
            let before_rows = crate::viewport_selection::build_hard_line_starts(old_bytes).starts;
            let retained_rows = crate::viewport_selection::build_hard_line_starts(bytes).starts;
            owned_rows.push(OwnedRetentionEntryRows {
                entry_id,
                removed_bytes: removed,
                before_rows,
                retained_rows,
                before_text: old_bytes.clone(),
                retained_text: bytes.clone(),
                assistant_before: None,
                assistant_retained: None,
            });
        }
        if let TranscriptEntry::AssistantTurn { id, segments, .. } = &mut *retained.command.entries.get_mut(entry_index)
        {
            let Some(committed) = committed_texts.get(id) else {
                continue;
            };
            let Some(old_index) = committed.index else {
                continue;
            };
            let TranscriptEntry::AssistantTurn {
                segments: old_segments, ..
            } = &host.entries()[old_index]
            else {
                continue;
            };
            let committed_len = committed.bytes.min(old_segments.text.len());
            let committed_text = &old_segments.text[..committed_len];
            let retained_text = &committed_text[removed.min(committed_text.len())..];
            segments.text = retained_text.to_vec();
            if removed > 0 {
                let assistant_before = assistant_wrap::retention_source_map(committed_text, columns);
                let assistant_retained = assistant_wrap::retention_source_map(retained_text, columns);
                owned_rows.push(OwnedRetentionEntryRows {
                    entry_id: *id,
                    removed_bytes: removed,
                    before_rows: assistant_before.rows.clone(),
                    retained_rows: assistant_retained.rows.clone(),
                    before_text: committed_text.to_vec(),
                    retained_text: retained_text.to_vec(),
                    assistant_before: Some(assistant_before),
                    assistant_retained: Some(assistant_retained),
                });
            }
        }
    }

    let mut after = prepare_transcript_source_interruptible(
        &RetainedStoreHost {
            store: &retained,
            columns,
        },
        None,
        None,
        None,
        checkpoint.as_deref_mut(),
    )?;
    after.ensure_line_index_interruptible(checkpoint.as_deref_mut())?;

    let next_ids = retained.rebuild_entry_id_set();
    let mut retiring = committed_identity
        .publication_entries
        .iter()
        .copied()
        .collect::<HashSet<_>>();
    let history = host.committed_history_visual_offset();
    let history_byte = before.byte_at_visual_offset(history);
    let publication_limit = host.publication_materialized_flow_len();

    for entry in host.entries() {
        if !finalized_publication_entry(host, next, entry) {
            continue;
        }
        if let Some(limit) = publication_limit
            && let Some(start) = entry_line_start(&before, entry.id())
            && start >= limit
        {
            continue;
        }
        if !next_ids.contains(&entry.id()) {
            retiring.insert(entry.id());
            continue;
        }
        for rows in &owned_rows {
            if rows.entry_id != entry.id() {
                continue;
            }
            let Some(start) = entry_line_start(&before, entry.id()) else {
                break;
            };
            let removed_end = start
                + if let Some(assistant_before) = &rows.assistant_before {
                    assistant_before.rendered_at(rows.removed_bytes)
                } else {
                    rows.removed_bytes
                };
            if removed_end > history_byte {
                retiring.insert(entry.id());
            }
            break;
        }
    }

    let mut publication_entries = Vec::new();
    let mut publication_owner = None;
    for (index, line) in before.line_provenance.iter().enumerate() {
        publication_owner = rewrite_publication::publication_owner(publication_owner, *line);
        if before.transcript_visual_row_offsets[index + 1] <= history {
            continue;
        }
        if let Some(id) = publication_owner
            && retiring.remove(&id)
        {
            publication_entries.push(id);
        }
    }

    preserve_publication_entries::<F>(
        &before,
        &mut after,
        &publication_entries,
        publication_limit,
        checkpoint.as_deref_mut(),
    )?;

    let entry_rows = owned_rows
        .iter()
        .filter(|rows| !publication_entries.contains(&rows.entry_id))
        .map(|rows| RetentionEntryRows {
            entry_id: rows.entry_id,
            removed_bytes: rows.removed_bytes,
            before: &rows.before_rows,
            retained: &rows.retained_rows,
            raw_before: rows.assistant_before.is_none().then_some(rows.before_text.as_slice()),
            raw_retained: &rows.retained_text,
            assistant_before: rows.assistant_before.clone(),
            assistant_retained: rows.assistant_retained.clone(),
        })
        .collect::<Vec<_>>();
    let mapping = RetentionRebase::new(&before, &after, &entry_rows);
    let retained_identity = RetentionIdentity::capture(
        &RetainedStoreHost {
            store: &retained,
            columns,
        },
        &after,
    );
    build_checkpoint::poll(checkpoint)?;
    host.rebase_retained_transcript(&mapping, retained_identity);
    Ok(true)
}

/// Releases publication entries whose history floor has scrolled past.
pub fn settle_transcript_publication<F>(
    host: &mut impl TranscriptPublicationRebaseHost,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<bool, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    build_checkpoint::poll(checkpoint.as_deref_mut())?;
    let Some(identity) = host.committed_retention_identity() else {
        return Ok(false);
    };
    if identity.publication_entries.is_empty() || host.full_transcript_active() || host.pending_resume_source_active() {
        return Ok(false);
    }
    if host.committed_history_visual_offset() < identity.publication_release_floor {
        return Ok(false);
    }
    let Some(before) = host.prepare_committed_retention_source_interruptible(checkpoint.as_deref_mut())? else {
        return Ok(false);
    };
    let mut released = identity.publication_entries.iter().copied().collect::<HashSet<_>>();
    let history = host.committed_history_visual_offset();
    let mut owner = None;
    for (index, line) in before.line_provenance.iter().enumerate() {
        owner = rewrite_publication::publication_owner(owner, *line);
        if before.transcript_visual_row_offsets[index + 1] <= history {
            continue;
        }
        if let Some(id) = owner {
            released.remove(&id);
        }
    }
    if released.is_empty() {
        return Ok(false);
    }
    let store_snapshot = host.store().clone();
    let _ = rebase_transcript_rewrite::<F>(host, &store_snapshot, &[], checkpoint)?;
    host.store_mut().mark_transcript_content_dirty();
    Ok(true)
}

struct RetainedStoreHost<'a> {
    store: &'a TranscriptStore,
    columns: u16,
}

impl TranscriptPreparationState for RetainedStoreHost<'_> {
    fn entries(&self) -> &[TranscriptEntry] {
        &self.store.command.entries
    }

    fn tool_details(&self) -> &[crate::transcript_blocks::ToolDetailRecord] {
        &self.store.command.tool_details
    }

    fn command_output_blocks(&self) -> &[crate::command_output_runtime::CommandOutputBlock] {
        &self.store.command.command_output_blocks
    }

    fn folded_command_blocks(&self) -> &[crate::command_output_runtime::FoldedCommandBlock] {
        &self.store.command.folded_command_blocks
    }

    fn transcript_bytes(&self) -> &[u8] {
        &self.store.transcript
    }

    fn columns(&self) -> u16 {
        self.columns
    }

    fn command_output_render_policy(&self) -> crate::command_output_runtime::CommandOutputRenderPolicy<'_> {
        self.store.command.command_output_render
    }

    fn presentation_mode(&self) -> crate::retired_settings::PresentationMode {
        self.store.presentation_mode
    }

    fn collapse_tool_calls(&self) -> bool {
        self.store.collapse_tool_calls
    }
}
