//! Detached preparation of transcript bytes and line metadata.

use std::collections::HashMap;

use crate::retired_settings::PresentationMode;
use trogonai_harness_output::{Candidates, ToolTurnFloor};
use trogonai_harness_types::{ToolPresentationGroupId, TurnId};

use crate::build_checkpoint::{self, BuildCheckpoint, BuildCheckpointError};
use crate::command_output_runtime::{
    CommandOutputBlock, CommandOutputRenderPolicy, FoldedCommandBlock,
    render_compact_command_output_with_process_presentation,
};
use crate::frame_layout::TranscriptFlowPreview;
use crate::tool_group_projection::{self, Projection, ProjectionAction, SummaryStyle};
use crate::transcript_blocks::{
    self, EntryRenderAction, LineProvenance, RawEntryClass, ToolDetailRecord, TranscriptBlockKind, TranscriptEntry,
    TranscriptPreparationOptions,
};
use crate::viewport_selection::{
    VisibleTranscriptLine, build_hard_line_starts, build_hard_line_starts_interruptible, hard_line_ref_at,
    visible_from_transcript,
};

/// State read while preparing a detached transcript source.
pub trait TranscriptPreparationState {
    /// Retained semantic transcript entries.
    fn entries(&self) -> &[TranscriptEntry];

    /// Retained tool presentation details.
    fn tool_details(&self) -> &[ToolDetailRecord];

    /// Structured command-output blocks.
    fn command_output_blocks(&self) -> &[CommandOutputBlock];

    /// Command output hidden behind transcript summaries.
    fn folded_command_blocks(&self) -> &[FoldedCommandBlock];

    /// Cached transcript bytes used when no semantic entries exist.
    fn transcript_bytes(&self) -> &[u8];

    /// Active terminal columns.
    fn columns(&self) -> u16;

    /// Current command-output rendering policy.
    fn command_output_render_policy(&self) -> CommandOutputRenderPolicy<'_>;

    /// Current transcript presentation mode.
    fn presentation_mode(&self) -> PresentationMode;

    /// One-based cursor row.
    fn cursor_row(&self) -> u16 {
        1
    }

    /// One-based cursor column.
    fn cursor_col(&self) -> u16 {
        1
    }

    /// First row whose content can still be replaced.
    fn replaceable_row(&self) -> u16 {
        1
    }

    /// Whether the cached final line is replaceable.
    fn replaceable_last_line(&self) -> bool {
        false
    }

    /// Cached byte offset of the replaceable suffix.
    fn replaceable_start(&self) -> usize {
        0
    }

    /// Maximum cached transcript bytes.
    fn max_transcript_bytes(&self) -> usize {
        usize::MAX
    }

    /// Whether the cached transcript starts at the document origin.
    fn transcript_cache_origin_untrimmed(&self) -> bool {
        false
    }

    /// Whether full-transcript folded rows are expanded.
    fn full_transcript_active(&self) -> bool {
        false
    }

    /// Whether a frame has already been committed.
    fn has_committed_frame(&self) -> bool {
        false
    }

    /// Whether line provenance is being observed.
    fn observation_enabled(&self) -> bool {
        false
    }

    /// Style used by minimal tool-group summaries.
    fn minimal_summary_style(&self) -> SummaryStyle<'_> {
        SummaryStyle::default()
    }

    /// Whether compact transcript tool groups render only their summary header.
    fn collapse_tool_calls(&self) -> bool {
        false
    }

    /// Identity captured with the current committed inline source.
    fn committed_retention_identity(&self) -> Option<&RetentionIdentity> {
        None
    }

    /// Reconstructs the source captured with the current committed projection.
    fn prepare_committed_retention_source(&self) -> Option<TranscriptPreparationSource> {
        None
    }
}

mod constants;
mod publication;
mod retention_identity;
use constants::{COMPACT_MARKER_STYLE, COMPACT_STATUSLINE_STYLE};
pub use publication::{capture_publication_release_floor, preserve_publication_entries, publication_owner};
pub use retention_identity::{RetentionIdentity, RetentionTextExtent};

fn compact_transcript_summary_style() -> SummaryStyle<'static> {
    SummaryStyle {
        marker_style: COMPACT_MARKER_STYLE,
        text_style: COMPACT_STATUSLINE_STYLE,
        reset_style: b"\x1b[0m",
    }
}

/// Owned transcript bytes and metadata prepared without mutating retained state.
#[derive(Clone, Debug)]
pub struct TranscriptPreparationSource {
    /// Rendered transcript bytes.
    pub bytes: Vec<u8>,
    /// One-based transcript positions of folded summaries.
    pub folded_summary_indices: Vec<usize>,
    /// Origin of each rendered hard line.
    pub line_provenance: Vec<LineProvenance>,
    /// Entry ids whose terminal projections remain owned by the committed flow.
    pub publication_entries: Vec<u32>,
    /// Byte offset through which publication entries remain owned.
    pub publication_owned_end: usize,
    /// Geometry available before viewport selection.
    pub preview: TranscriptFlowPreview,
    /// Final visible semantic block.
    pub tail_kind: Option<TranscriptBlockKind>,
    /// Entry requested for paint-time tracking.
    pub tracked_entry_id: Option<u32>,
    /// First hard line belonging to the tracked entry.
    pub tracked_entry_start_line: Option<usize>,
    /// Whether the final line can still be replaced.
    pub replaceable_last_line: bool,
    /// Byte offset where replacement starts.
    pub replaceable_start: usize,
    /// First row whose content can still be replaced.
    pub replaceable_row: u16,
    /// First line after a leading welcome block.
    pub welcome_cut_line: Option<usize>,
    /// Complete leading welcome boundary.
    pub welcome_boundary: Option<transcript_blocks::LeadingWelcomeBoundary>,
    /// Terminal columns used for preparation.
    pub columns: u16,
    /// Whether semantic entries, rather than the cache, produced the bytes.
    pub recorded_entries_authoritative: bool,
    /// Whether the source starts at the uncapped document origin.
    pub cache_origin_untrimmed: bool,
    /// Starting byte offset of every hard line.
    pub hard_line_starts: Vec<usize>,
    /// Whether the bytes end with a newline.
    pub hard_lines_end_with_newline: bool,
    /// Hard lines backed by the captured transcript.
    pub transcript_visible_lines: Vec<VisibleTranscriptLine<'static>>,
    /// Visual rows occupied by each transcript line.
    pub transcript_line_visual_rows: Vec<u16>,
    /// Prefix sum of visual rows.
    pub transcript_visual_row_offsets: Vec<u32>,
    /// Boundaries that prevent premature terminal-history release.
    pub finality: Candidates,
}

impl TranscriptPreparationSource {
    /// Lazily builds line references and visual-row indexes.
    pub fn ensure_line_index(&mut self) {
        self.ensure_line_index_interruptible::<fn() -> bool>(None)
            .expect("no checkpoint can report pending input");
    }

    /// Lazily builds line indexes with bounded interruption checks.
    pub fn ensure_line_index_interruptible<F>(
        &mut self,
        mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<(), BuildCheckpointError>
    where
        F: FnMut() -> bool,
    {
        if self.bytes.is_empty() {
            return build_checkpoint::poll(checkpoint);
        }
        if !self.hard_line_starts.is_empty() {
            return Ok(());
        }
        let hard_lines = build_hard_line_starts_interruptible(&self.bytes, checkpoint.as_deref_mut())?;
        let mut rows = Vec::with_capacity(hard_lines.len());
        let mut visible = Vec::with_capacity(hard_lines.len());
        let mut offsets = Vec::with_capacity(hard_lines.len() + 1);
        offsets.push(0_u32);
        for index in 0..hard_lines.len() {
            let line_ref = hard_line_ref_at(&hard_lines, self.bytes.len(), index);
            let line = line_ref.resolve(&self.bytes);
            build_checkpoint::consume(checkpoint.as_deref_mut(), line.len())?;
            let visual_rows = transcript_blocks::visual_rows_for_line(line, self.columns);
            rows.push(visual_rows);
            visible.push(visible_from_transcript(line_ref));
            offsets.push(
                offsets
                    .last()
                    .copied()
                    .expect("initial visual-row offset")
                    .saturating_add(u32::from(visual_rows)),
            );
        }
        self.hard_line_starts = hard_lines.starts;
        self.hard_lines_end_with_newline = hard_lines.ends_with_newline;
        self.transcript_visible_lines = visible;
        self.transcript_line_visual_rows = rows;
        self.transcript_visual_row_offsets = offsets;
        Ok(())
    }

    /// Returns the byte offset for one visual row offset.
    #[must_use]
    pub fn byte_at_visual_offset(&self, offset: u32) -> usize {
        for (line, start) in self.hard_line_starts.iter().enumerate() {
            if self
                .transcript_visual_row_offsets
                .get(line + 1)
                .is_some_and(|next| *next <= offset)
            {
                continue;
            }
            let end = self.hard_line_starts.get(line + 1).copied().unwrap_or(self.bytes.len());
            return *start
                + crate::transcript_measure::skip_visual_rows_in_line(
                    &self.bytes[*start..end],
                    self.columns,
                    offset.saturating_sub(self.transcript_visual_row_offsets[line]) as u16,
                );
        }
        self.bytes.len()
    }
}

/// Prepares a source with line indexes for retention rebasing.
pub fn prepare_retention_source(state: &impl TranscriptPreparationState) -> TranscriptPreparationSource {
    let mut source = prepare_transcript_source(state, None);
    source.ensure_line_index();
    source
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FinalityNominationKind {
    MutationPin,
    ToolTurn,
    AssistantTail,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FinalityNomination {
    entry_id: u32,
    kind: FinalityNominationKind,
    turn: TurnId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ToolFinalityIdentity {
    turn: TurnId,
    presentation_group_id: Option<ToolPresentationGroupId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ToolTurnNomination {
    earliest_entry_id: u32,
    selected_entry_id: u32,
    selected_group_id: Option<ToolPresentationGroupId>,
}

fn entry_hidden_by_actions(actions: &[ProjectionAction], index: usize) -> bool {
    matches!(actions.get(index), Some(ProjectionAction::Hide))
}

fn collect_finality_nominations(
    state: &impl TranscriptPreparationState,
    omitted_entry_id: Option<u32>,
    actions: &[ProjectionAction],
) -> Vec<FinalityNomination> {
    let identities = state
        .tool_details()
        .iter()
        .filter_map(|detail| {
            let identity = detail.presentation_group_id.map_or_else(
                || {
                    detail.lifecycle_id.as_ref().map(|lifecycle| ToolFinalityIdentity {
                        turn: lifecycle.turn,
                        presentation_group_id: None,
                    })
                },
                |group| {
                    Some(ToolFinalityIdentity {
                        turn: group.turn,
                        presentation_group_id: Some(group),
                    })
                },
            )?;
            Some((detail.entry_id, identity))
        })
        .collect::<HashMap<_, _>>();

    let mut mutation_pin_entry_id = None;
    let mut turns = HashMap::<TurnId, ToolTurnNomination>::new();
    for (index, entry) in state.entries().iter().enumerate() {
        let entry_id = entry.id();
        if omitted_entry_id == Some(entry_id) || entry_hidden_by_actions(actions, index) {
            continue;
        }
        let identity = match entry {
            TranscriptEntry::RawBytes {
                class: RawEntryClass::ToolStatus,
                ..
            } => identities.get(&entry_id).copied(),
            _ => None,
        };
        if mutation_pin_entry_id.is_none() {
            let pinned = match entry {
                TranscriptEntry::RawBytes { lifecycle_pinned, .. } => *lifecycle_pinned && identity.is_none(),
                TranscriptEntry::SemanticNotice {
                    inline_hidden: false,
                    pending_replacement,
                    ..
                } => *pending_replacement,
                _ => false,
            };
            if pinned {
                mutation_pin_entry_id = Some(entry_id);
            }
        }
        let Some(identity) = identity else {
            continue;
        };
        let turn = turns.entry(identity.turn).or_insert(ToolTurnNomination {
            earliest_entry_id: entry_id,
            selected_entry_id: entry_id,
            selected_group_id: identity.presentation_group_id,
        });
        let Some(selected_group) = turn.selected_group_id else {
            continue;
        };
        let Some(group) = identity.presentation_group_id else {
            turn.selected_entry_id = turn.earliest_entry_id;
            turn.selected_group_id = None;
            continue;
        };
        if group.anchor_step > selected_group.anchor_step {
            turn.selected_entry_id = entry_id;
            turn.selected_group_id = Some(group);
        }
    }

    let mut nominations = Vec::new();
    for (index, entry) in state.entries().iter().enumerate() {
        let entry_id = entry.id();
        if omitted_entry_id == Some(entry_id) || entry_hidden_by_actions(actions, index) {
            continue;
        }
        if mutation_pin_entry_id == Some(entry_id) {
            nominations.push(FinalityNomination {
                entry_id,
                kind: FinalityNominationKind::MutationPin,
                turn: TurnId::new(0),
            });
        }
        if !matches!(
            entry,
            TranscriptEntry::RawBytes {
                inline_hidden: false,
                class: RawEntryClass::ToolStatus,
                ..
            }
        ) {
            continue;
        }
        let Some(identity) = identities.get(&entry_id) else {
            continue;
        };
        if turns
            .get(&identity.turn)
            .is_some_and(|turn| turn.selected_entry_id == entry_id)
        {
            nominations.push(FinalityNomination {
                entry_id,
                kind: FinalityNominationKind::ToolTurn,
                turn: identity.turn,
            });
        }
    }
    if let Some(TranscriptEntry::AssistantTurn { id, .. }) = state.entries().last()
        && omitted_entry_id != Some(*id)
        && !entry_hidden_by_actions(actions, state.entries().len() - 1)
    {
        nominations.push(FinalityNomination {
            entry_id: *id,
            kind: FinalityNominationKind::AssistantTail,
            turn: TurnId::new(0),
        });
    }
    nominations
}

#[derive(Clone, Debug)]
struct CommandOutputOverride {
    entry_id: u32,
    kind: TranscriptBlockKind,
    bytes: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
enum EntryIndices {
    #[default]
    Empty,
    Dense {
        first_id: u32,
        positions: Vec<usize>,
    },
    Sparse(HashMap<u32, usize>),
}

impl EntryIndices {
    fn build<F>(
        entries: &[TranscriptEntry],
        mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Self, BuildCheckpointError>
    where
        F: FnMut() -> bool,
    {
        let Some(first) = entries.first() else {
            return Ok(Self::Empty);
        };
        let mut minimum = first.id();
        let mut maximum = minimum;
        for entry in entries {
            build_checkpoint::tick(checkpoint.as_deref_mut())?;
            minimum = minimum.min(entry.id());
            maximum = maximum.max(entry.id());
        }
        let span = usize::try_from(u64::from(maximum) - u64::from(minimum) + 1).ok();
        if let Some(span) = span.filter(|span| *span <= entries.len().saturating_mul(2)) {
            let mut positions = Vec::with_capacity(span);
            while positions.len() < span {
                build_checkpoint::poll(checkpoint.as_deref_mut())?;
                positions.resize(positions.len().saturating_add(4096).min(span), usize::MAX);
            }
            for (index, entry) in entries.iter().enumerate() {
                build_checkpoint::tick(checkpoint.as_deref_mut())?;
                let slot = &mut positions[(u64::from(entry.id()) - u64::from(minimum)) as usize];
                if *slot == usize::MAX {
                    *slot = index;
                }
            }
            Ok(Self::Dense {
                first_id: minimum,
                positions,
            })
        } else {
            let mut positions = HashMap::with_capacity(entries.len());
            for (index, entry) in entries.iter().enumerate() {
                build_checkpoint::tick(checkpoint.as_deref_mut())?;
                positions.entry(entry.id()).or_insert(index);
            }
            Ok(Self::Sparse(positions))
        }
    }

    fn get(&self, entry_id: &u32) -> Option<&usize> {
        match self {
            Self::Empty => None,
            Self::Dense { first_id, positions } => {
                let offset = usize::try_from(entry_id.checked_sub(*first_id)?).ok()?;
                positions.get(offset).filter(|index| **index != usize::MAX)
            }
            Self::Sparse(positions) => positions.get(entry_id),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct CommandOutputOverrides {
    items: Vec<CommandOutputOverride>,
    entry_indices: EntryIndices,
}

fn process_presentation_for_block(
    state: &impl TranscriptPreparationState,
    block: &CommandOutputBlock,
) -> Option<trogonai_harness_types::CommandProcessOutcome> {
    state.tool_details().iter().find_map(|detail| {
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

fn build_command_output_overrides_interruptible<F>(
    state: &impl TranscriptPreparationState,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<CommandOutputOverrides, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut overrides = CommandOutputOverrides::default();
    if state.columns() == 0 {
        return Ok(overrides);
    }
    if !state.tool_details().is_empty() || !state.command_output_blocks().is_empty() {
        overrides.entry_indices = EntryIndices::build(state.entries(), checkpoint.as_deref_mut())?;
    }
    for detail in state.tool_details() {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        if !detail.is_captured_command() {
            continue;
        }
        let Some(&entry_index) = overrides.entry_indices.get(&detail.entry_id) else {
            continue;
        };
        let TranscriptEntry::RawBytes {
            inline_hidden: false,
            bytes,
            class: RawEntryClass::ToolStatus,
            ..
        } = &state.entries()[entry_index]
        else {
            continue;
        };
        overrides.items.push(CommandOutputOverride {
            entry_id: detail.entry_id,
            kind: TranscriptBlockKind::ToolStatus,
            bytes: transcript_blocks::format_compact_command_status(bytes, state.columns()),
        });
    }
    for block in state.command_output_blocks() {
        build_checkpoint::poll(checkpoint.as_deref_mut())?;
        let projection = render_compact_command_output_with_process_presentation(
            block,
            state.command_output_render_policy(),
            state.columns(),
            process_presentation_for_block(state, block),
        );
        for entry in projection.entries {
            overrides.items.push(CommandOutputOverride {
                entry_id: entry.entry_id,
                kind: TranscriptBlockKind::CommandOutput,
                bytes: projection.bytes[entry.byte_start..entry.byte_end].to_vec(),
            });
        }
    }
    Ok(overrides)
}

fn build_command_output_overrides(state: &impl TranscriptPreparationState) -> CommandOutputOverrides {
    build_command_output_overrides_interruptible::<fn() -> bool>(state, None)
        .expect("no checkpoint can report pending input")
}

fn apply_command_output_overrides(actions: &mut [ProjectionAction], overrides: &CommandOutputOverrides) {
    for value in &overrides.items {
        let Some(&index) = overrides.entry_indices.get(&value.entry_id) else {
            continue;
        };
        if actions.get(index) != Some(&ProjectionAction::Keep) {
            continue;
        }
        actions[index] = ProjectionAction::Override {
            kind: value.kind,
            bytes: value.bytes.clone(),
            line_provenance: Vec::new(),
        };
    }
}

fn build_command_output_actions(overrides: &CommandOutputOverrides, entry_count: usize) -> Vec<ProjectionAction> {
    if overrides.items.is_empty() {
        return Vec::new();
    }
    let mut actions = vec![ProjectionAction::Keep; entry_count];
    apply_command_output_overrides(&mut actions, overrides);
    actions
}

fn build_compact_transcript_projection_interruptible<F>(
    state: &impl TranscriptPreparationState,
    overrides: &CommandOutputOverrides,
    focused_entry_id: Option<u32>,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Projection, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut projection = tool_group_projection::build_styled_focused_interruptible(
        state.entries(),
        state.tool_details(),
        state.columns(),
        focused_entry_id,
        state.collapse_tool_calls(),
        compact_transcript_summary_style(),
        state.command_output_render_policy().styles,
        checkpoint,
    )?;
    apply_command_output_overrides(&mut projection.entry_actions, overrides);
    Ok(projection)
}

fn build_compact_transcript_projection(
    state: &impl TranscriptPreparationState,
    overrides: &CommandOutputOverrides,
    focused_entry_id: Option<u32>,
) -> Projection {
    build_compact_transcript_projection_interruptible::<fn() -> bool>(state, overrides, focused_entry_id, None)
        .expect("no checkpoint can report pending input")
}

fn entry_render_actions(actions: &[ProjectionAction]) -> Vec<EntryRenderAction<'_>> {
    actions
        .iter()
        .map(|action| match action {
            ProjectionAction::Keep => EntryRenderAction::Keep,
            ProjectionAction::Hide => EntryRenderAction::Hide,
            ProjectionAction::Override {
                kind,
                bytes,
                line_provenance,
            } => EntryRenderAction::Override {
                kind: *kind,
                bytes,
                line_provenance,
            },
        })
        .collect()
}

/// Renders the compact transcript without changing retained state.
#[must_use]
pub fn render_compact_transcript_bytes(state: &impl TranscriptPreparationState) -> Vec<u8> {
    let overrides = build_command_output_overrides(state);
    let actions = if state.presentation_mode() == PresentationMode::Legacy {
        build_command_output_actions(&overrides, state.entries().len())
    } else {
        build_compact_transcript_projection(state, &overrides, None).entry_actions
    };
    let render_actions = entry_render_actions(&actions);
    transcript_blocks::render_entries_with_projection_to_bytes(
        state.entries(),
        state.columns(),
        state.command_output_render_policy().styles,
        &render_actions,
        state.presentation_mode(),
    )
}

/// Prepares the ordinary transcript and optionally tracks one entry.
#[must_use]
pub fn prepare_transcript_source(
    state: &impl TranscriptPreparationState,
    tracked_entry_id: Option<u32>,
) -> TranscriptPreparationSource {
    prepare_transcript_source_interruptible::<fn() -> bool>(state, tracked_entry_id, None, None, None)
        .expect("no checkpoint can report pending input")
}

/// Prepares a transcript while excluding the focused entry's stable group row.
#[must_use]
pub fn prepare_transcript_source_with_focused_entry(
    state: &impl TranscriptPreparationState,
    focused_entry_id: u32,
) -> TranscriptPreparationSource {
    prepare_transcript_source_interruptible::<fn() -> bool>(
        state,
        Some(focused_entry_id),
        Some(focused_entry_id),
        None,
        None,
    )
    .expect("no checkpoint can report pending input")
}

/// Prepares a transcript while omitting one entry.
#[must_use]
pub fn prepare_transcript_source_omitting_entry(
    state: &impl TranscriptPreparationState,
    omitted_entry_id: u32,
) -> TranscriptPreparationSource {
    prepare_transcript_source_interruptible::<fn() -> bool>(state, None, None, Some(omitted_entry_id), None)
        .expect("no checkpoint can report pending input")
}

/// Prepares a transcript with bounded interruption checks.
pub fn prepare_transcript_source_interruptible<F>(
    state: &impl TranscriptPreparationState,
    tracked_entry_id: Option<u32>,
    focused_entry_id: Option<u32>,
    omitted_entry_id: Option<u32>,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<TranscriptPreparationSource, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let overrides = build_command_output_overrides_interruptible(state, checkpoint.as_deref_mut())?;
    let actions =
        if state.presentation_mode() == PresentationMode::Minimal && !state.entries().is_empty() && state.columns() > 0
        {
            build_compact_transcript_projection_interruptible(
                state,
                &overrides,
                focused_entry_id,
                checkpoint.as_deref_mut(),
            )?
            .entry_actions
        } else {
            build_command_output_actions(&overrides, state.entries().len())
        };
    prepare_transcript_source_internal(state, tracked_entry_id, omitted_entry_id, actions, checkpoint)
}

fn prepare_transcript_source_internal<F>(
    state: &impl TranscriptPreparationState,
    tracked_entry_id: Option<u32>,
    omitted_entry_id: Option<u32>,
    actions: Vec<ProjectionAction>,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<TranscriptPreparationSource, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut rendered_from_entries = false;
    let mut trailing_boundary_blank_rows = 0;
    let mut tracked_entry_start_line = None;
    let mut replaceable_entry_start_byte = None;
    let mut finality = Candidates::default();

    let (mut bytes, mut folded_summary_indices, mut line_provenance) =
        if !state.entries().is_empty() && state.columns() > 0 {
            rendered_from_entries = true;
            let capture_provenance = true;
            let replaceable_entry_id = if state.replaceable_last_line() {
                match state.entries().last() {
                    Some(TranscriptEntry::RawBytes { id, .. }) => Some(*id),
                    _ => None,
                }
            } else {
                None
            };
            let nominations = collect_finality_nominations(state, omitted_entry_id, &actions);
            let finality_entry_ids = nominations
                .iter()
                .map(|nomination| nomination.entry_id)
                .collect::<Vec<_>>();
            let summary_entry_ids = state
                .folded_command_blocks()
                .iter()
                .map(|block| block.summary_entry_id)
                .collect::<Vec<_>>();
            let render_actions = entry_render_actions(&actions);
            let rendered = transcript_blocks::render_entries_for_preparation_interruptible(
                state.entries(),
                state.columns(),
                state.command_output_render_policy().styles,
                TranscriptPreparationOptions {
                    target_entry_id: tracked_entry_id,
                    target_byte_entry_id: replaceable_entry_id,
                    finality_entry_ids: &finality_entry_ids,
                    omitted_entry_id,
                    entry_actions: &render_actions,
                    folded_summary_entry_ids: &summary_entry_ids,
                    capture_provenance,
                    entry_overrides: &[],
                    mode: state.presentation_mode(),
                },
                checkpoint.as_deref_mut(),
            )?;
            trailing_boundary_blank_rows = rendered.trailing_boundary_blank_rows;
            tracked_entry_start_line = rendered.target_entry_start_line;
            replaceable_entry_start_byte = rendered.target_entry_start_byte;
            for (nomination, start) in nominations.iter().zip(rendered.finality_entry_start_bytes) {
                // An entry that rendered no bytes cannot bound a releasable
                // prefix, so the complete flow remains mutable.
                let start = start.unwrap_or(0);
                match nomination.kind {
                    FinalityNominationKind::MutationPin => {
                        finality.mutation_pin_start = Some(start);
                    }
                    FinalityNominationKind::ToolTurn => {
                        finality.tool_turn_floors.push(ToolTurnFloor {
                            turn: nomination.turn,
                            start_byte: start,
                        });
                    }
                    FinalityNominationKind::AssistantTail => {
                        finality.assistant_tail_start = Some(start);
                    }
                }
            }
            (
                rendered.bytes,
                rendered.folded_summary_indices,
                rendered.line_provenance,
            )
        } else {
            let bytes = state.transcript_bytes().to_vec();
            let indices = state
                .folded_command_blocks()
                .iter()
                .map(|block| block.summary_transcript_index)
                .collect();
            let provenance = if state.observation_enabled() {
                unattributed_line_provenance(&bytes)
            } else {
                Vec::new()
            };
            (bytes, indices, provenance)
        };

    let mut replaceable_last_line = state.replaceable_last_line();
    let mut replaceable_start = state.replaceable_start();
    if replaceable_last_line && !state.entries().is_empty() {
        match state.entries().last() {
            Some(TranscriptEntry::RawBytes { .. }) => {
                if let Some(start) = replaceable_entry_start_byte {
                    replaceable_start = start;
                } else {
                    replaceable_last_line = false;
                    replaceable_start = 0;
                }
            }
            _ => {
                replaceable_last_line = false;
                replaceable_start = 0;
            }
        }
    }

    let tail_start = if rendered_from_entries {
        0
    } else {
        capped_tail_start(&bytes, state.max_transcript_bytes())
    };
    let cache_origin_untrimmed = tail_start == 0
        && omitted_entry_id.is_none()
        && (rendered_from_entries || state.transcript_cache_origin_untrimmed());
    let retained_len = bytes.len() - tail_start;
    let removed_line_count = bytes[..tail_start].iter().filter(|byte| **byte == b'\n').count();
    let retained_origin_is_line_start = tail_start == 0 || bytes[tail_start - 1] == b'\n';
    for summary_index in &mut folded_summary_indices {
        if *summary_index == 0 {
            continue;
        }
        *summary_index = rebase_line_index_for_capped_tail(
            *summary_index - 1,
            retained_len,
            removed_line_count,
            retained_origin_is_line_start,
        )
        .map_or(0, |index| index + 1);
    }
    tracked_entry_start_line = tracked_entry_start_line.and_then(|line_index| {
        rebase_line_index_for_capped_tail(
            line_index,
            retained_len,
            removed_line_count,
            retained_origin_is_line_start,
        )
    });
    if replaceable_last_line {
        if retained_len == 0 || replaceable_start >= bytes.len() {
            replaceable_last_line = false;
            replaceable_start = 0;
        } else if replaceable_start > tail_start {
            replaceable_start -= tail_start;
        } else {
            replaceable_start = 0;
        }
    }
    if tail_start > 0 {
        let capped = bytes[tail_start..].to_vec();
        if !line_provenance.is_empty() {
            line_provenance = rebase_line_provenance_for_capped_tail(
                &line_provenance,
                &capped,
                removed_line_count,
                retained_origin_is_line_start,
            );
        }
        bytes = capped;
    }

    let render_actions = entry_render_actions(&actions);
    let tail_kind = transcript_blocks::compact_tail_visible_block_kind_for_projection(
        state.entries(),
        omitted_entry_id,
        &render_actions,
    );
    let preview = transcript_flow_preview_from_source_interruptible(
        state,
        &bytes,
        &folded_summary_indices,
        trailing_boundary_blank_rows,
        replaceable_last_line,
        tail_kind,
        checkpoint,
    )?;
    let welcome_boundary = if tail_start == 0 {
        transcript_blocks::leading_welcome_boundary(
            state.entries(),
            state.columns(),
            state.command_output_render_policy().styles,
        )
    } else {
        None
    };
    let welcome_cut_line = if tail_start > 0 || state.has_committed_frame() {
        None
    } else {
        transcript_blocks::leading_welcome_cut_line(
            state.entries(),
            state.columns(),
            state.command_output_render_policy().styles,
        )
    };

    let mut source = TranscriptPreparationSource {
        bytes,
        folded_summary_indices,
        line_provenance,
        publication_entries: Vec::new(),
        publication_owned_end: 0,
        preview,
        tail_kind,
        tracked_entry_id,
        tracked_entry_start_line,
        replaceable_last_line,
        replaceable_start,
        replaceable_row: state.replaceable_row(),
        welcome_cut_line,
        welcome_boundary,
        columns: state.columns(),
        recorded_entries_authoritative: rendered_from_entries,
        cache_origin_untrimmed,
        hard_line_starts: Vec::new(),
        hard_lines_end_with_newline: false,
        transcript_visible_lines: Vec::new(),
        transcript_line_visual_rows: Vec::new(),
        transcript_visual_row_offsets: Vec::new(),
        finality,
    };
    if !state.full_transcript_active()
        && let Some(identity) = state.committed_retention_identity()
        && !identity.publication_entries.is_empty()
        && let Some(before) = state.prepare_committed_retention_source()
    {
        preserve_publication_entries::<F>(&before, &mut source, &identity.publication_entries, None, None)?;
    }
    Ok(source)
}

/// Prepares an already-selected full-transcript visual window.
#[must_use]
pub fn prepare_full_transcript_viewport_source(
    state: &impl TranscriptPreparationState,
    bytes: Vec<u8>,
) -> TranscriptPreparationSource {
    prepare_full_transcript_viewport_source_interruptible::<fn() -> bool>(state, bytes, None)
        .expect("no checkpoint can report pending input")
}

/// Prepares a full-transcript window with bounded interruption checks.
pub fn prepare_full_transcript_viewport_source_interruptible<F>(
    state: &impl TranscriptPreparationState,
    bytes: Vec<u8>,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<TranscriptPreparationSource, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let line_provenance = if state.observation_enabled() {
        unattributed_line_provenance(&bytes)
    } else {
        Vec::new()
    };
    let tail_kind = transcript_blocks::tail_visible_block_kind(state.entries());
    let preview =
        transcript_flow_preview_from_source_interruptible(state, &bytes, &[], 0, false, tail_kind, checkpoint)?;
    Ok(TranscriptPreparationSource {
        bytes,
        folded_summary_indices: Vec::new(),
        line_provenance,
        publication_entries: Vec::new(),
        publication_owned_end: 0,
        preview,
        tail_kind,
        tracked_entry_id: None,
        tracked_entry_start_line: None,
        replaceable_last_line: false,
        replaceable_start: 0,
        replaceable_row: state.replaceable_row(),
        welcome_cut_line: None,
        welcome_boundary: None,
        columns: state.columns(),
        recorded_entries_authoritative: false,
        cache_origin_untrimmed: false,
        hard_line_starts: Vec::new(),
        hard_lines_end_with_newline: false,
        transcript_visible_lines: Vec::new(),
        transcript_line_visual_rows: Vec::new(),
        transcript_visual_row_offsets: Vec::new(),
        finality: Candidates::default(),
    })
}

/// Builds a reusable line index for one bounded full-transcript window.
pub fn prepare_indexed_full_transcript_window_source_interruptible<F>(
    bytes: Vec<u8>,
    cols: u16,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<TranscriptPreparationSource, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut source = TranscriptPreparationSource {
        bytes,
        folded_summary_indices: Vec::new(),
        line_provenance: Vec::new(),
        publication_entries: Vec::new(),
        publication_owned_end: 0,
        preview: TranscriptFlowPreview {
            natural_visual_rows: 0,
            replaceable_row: 1,
            ..TranscriptFlowPreview::default()
        },
        tail_kind: None,
        tracked_entry_id: None,
        tracked_entry_start_line: None,
        replaceable_last_line: false,
        replaceable_start: 0,
        replaceable_row: 1,
        welcome_cut_line: None,
        welcome_boundary: None,
        columns: cols,
        recorded_entries_authoritative: false,
        cache_origin_untrimmed: false,
        hard_line_starts: Vec::new(),
        hard_lines_end_with_newline: false,
        transcript_visible_lines: Vec::new(),
        transcript_line_visual_rows: Vec::new(),
        transcript_visual_row_offsets: Vec::new(),
        finality: Candidates::default(),
    };
    source.ensure_line_index_interruptible(checkpoint)?;
    let total_rows = source.transcript_visual_row_offsets.last().copied().unwrap_or(0);
    source.preview.natural_visual_rows = u16::try_from(total_rows.min(u32::from(u16::MAX))).unwrap_or(u16::MAX);
    Ok(source)
}

fn unattributed_line_provenance(bytes: &[u8]) -> Vec<LineProvenance> {
    vec![LineProvenance::Unattributed; source_line_count(bytes)]
}

fn rebase_line_provenance_for_capped_tail(
    source: &[LineProvenance],
    retained_bytes: &[u8],
    removed_line_count: usize,
    retained_origin_is_line_start: bool,
) -> Vec<LineProvenance> {
    let retained_line_count = source_line_count(retained_bytes);
    if retained_line_count == 0 {
        return Vec::new();
    }
    let mut rebased = Vec::with_capacity(retained_line_count);
    let mut source_index = removed_line_count;
    if !retained_origin_is_line_start {
        rebased.push(LineProvenance::CappedContinuation);
        source_index += 1;
    }
    while rebased.len() < retained_line_count {
        rebased.push(
            source
                .get(source_index)
                .copied()
                .unwrap_or(LineProvenance::Unattributed),
        );
        source_index += 1;
    }
    rebased
}

fn source_line_count(bytes: &[u8]) -> usize {
    build_hard_line_starts(bytes).len()
}

fn transcript_flow_preview_from_source_interruptible<F>(
    state: &impl TranscriptPreparationState,
    bytes: &[u8],
    folded_summary_indices: &[usize],
    trailing_boundary_blank_rows: u16,
    replaceable_last_line: bool,
    tail_kind: Option<TranscriptBlockKind>,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<TranscriptFlowPreview, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut natural_rows = 0_u32;
    if !bytes.is_empty() {
        let hard_lines = build_hard_line_starts_interruptible(bytes, checkpoint.as_deref_mut())?;
        for transcript_index in 0..hard_lines.len() {
            if let Some(block) = folded_block_at_transcript_line(state, folded_summary_indices, transcript_index) {
                let effective_columns = if state.columns() > 2 {
                    state.columns() - 2
                } else {
                    state.columns()
                };
                for line in &block.lines {
                    build_checkpoint::consume(checkpoint.as_deref_mut(), line.text.len())?;
                    natural_rows = natural_rows.saturating_add(u32::from(transcript_blocks::visual_rows_for_line(
                        transcript_blocks::strip_trailing_newline(&line.text),
                        effective_columns,
                    )));
                }
                continue;
            }
            let line_ref = hard_line_ref_at(&hard_lines, bytes.len(), transcript_index);
            let line = line_ref.resolve(bytes);
            build_checkpoint::consume(checkpoint.as_deref_mut(), line.len())?;
            natural_rows = natural_rows.saturating_add(u32::from(transcript_blocks::visual_rows_for_line(
                line,
                state.columns(),
            )));
        }
    }
    Ok(TranscriptFlowPreview {
        natural_visual_rows: natural_rows.min(u32::from(u16::MAX)) as u16,
        trailing_boundary_blank_rows: if bytes.is_empty() {
            0
        } else {
            trailing_boundary_blank_rows
        },
        footer_boundary_gap_rows: transcript_blocks::footer_boundary_gap_rows_for_tail(
            (!bytes.is_empty()).then_some(tail_kind).flatten(),
        ),
        cursor_row: state.cursor_row(),
        cursor_col: state.cursor_col(),
        replaceable_row: state.replaceable_row(),
        tail_kind: (!bytes.is_empty()).then_some(tail_kind).flatten(),
        replaceable_active: replaceable_last_line,
        ..TranscriptFlowPreview::default()
    })
}

fn rebase_line_index_for_capped_tail(
    line_index: usize,
    retained_len: usize,
    removed_line_count: usize,
    retained_origin_is_line_start: bool,
) -> Option<usize> {
    if retained_len == 0 || line_index < removed_line_count {
        return None;
    }
    if line_index == removed_line_count && !retained_origin_is_line_start {
        return None;
    }
    Some(line_index - removed_line_count)
}

/// Returns the folded command block replacing a transcript line.
#[must_use]
pub fn folded_block_at_transcript_line<'a>(
    state: &'a impl TranscriptPreparationState,
    folded_summary_indices: &[usize],
    transcript_index: usize,
) -> Option<&'a FoldedCommandBlock> {
    if !state.full_transcript_active() {
        return None;
    }
    state
        .folded_command_blocks()
        .iter()
        .enumerate()
        .find(|(index, _)| folded_summary_indices.get(*index) == Some(&(transcript_index + 1)))
        .map(|(_, block)| block)
}

/// Counts visible transcript lines after expanding folded summaries.
#[must_use]
pub fn visible_transcript_line_count_from_source(
    state: &impl TranscriptPreparationState,
    transcript_total: usize,
    folded_summary_indices: &[usize],
) -> usize {
    if !state.full_transcript_active() {
        return transcript_total;
    }
    state
        .folded_command_blocks()
        .iter()
        .enumerate()
        .fold(transcript_total, |total, (index, block)| {
            let Some(&summary_index) = folded_summary_indices.get(index) else {
                return total;
            };
            if summary_index == 0 || summary_index > transcript_total {
                total
            } else {
                total - 1 + block.lines.len()
            }
        })
}

fn capped_tail_start(bytes: &[u8], limit: usize) -> usize {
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
        .map_or(raw_cut, |offset| raw_cut + offset + 1)
}

#[cfg(test)]
mod tests;
