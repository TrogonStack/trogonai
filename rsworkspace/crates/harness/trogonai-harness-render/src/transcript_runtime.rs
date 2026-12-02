//! Transcript runtime state, painting, and frame-commit orchestration.
//!
//! Retained-entry storage, command output, source preparation, viewport, painting, and full-
//! transcript projection delegate to sibling modules; this module composes those contracts and
//! owns commit/transition state.

use crate::retired_settings::PresentationMode;
use thiserror::Error;
use trogonai_harness_contracts::is_captured_command_call;
use trogonai_harness_host::terminal_output::TerminalOutput;
use trogonai_harness_input::MouseWheel;
use trogonai_harness_output::release::State as TranscriptReleaseState;
use trogonai_harness_output::worker::State as WorkerStatusState;
use trogonai_harness_output::{
    ActivityProjection, CancellationPresentation, Depth as TranscriptDepth, EntryId, ItemRow, LifecycleSnapshot,
    LifecycleTransition, ScrollDirection, StartAdmission, ToolActivityState, ToolLifecyclePhase,
    ToolPresentationRecord, TranscriptState,
};
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_text::markdown_payload::{CodeBlockPayload, TablePayload};
use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_tooling::command_replay::ReplaySpoolStore;
use trogonai_harness_types::{
    CommandProcessOutcome, FinishedTool, Layout, Metrics, PersistedToolResult, PersistedToolStatus, ProvisionalTool,
    SemanticNotice, StartedTool, StoredOutput, ToolActivityKind, ToolCall, ToolLifecycleEvent, ToolLifecycleId,
    ToolName, ToolOutcomeKind, ToolPresentationGroupId, TurnFinished, TurnId, TurnPresentationOutcome, TurnSummary,
    UserTurn,
};

use crate::activity_overlay::ActivityPlacement;
use crate::build_checkpoint::{BuildCheckpoint, BuildCheckpointError};
use crate::command_output_runtime::{self, CommandOutputRuntimeError};
use crate::footer_viewport::FooterViewport;
use crate::frame_layout::CommittedLayoutSnapshot;
use crate::frame_retention::{
    RetainedTranscriptBody, StableRetainCandidate, TranscriptBodyDisposition, stable_retained_transcript_body,
    transcript_area_has_destructive_invalidation,
};
use crate::frame_scroll_plan::{
    self, FrameDocumentAppend, FrameDocumentAppendClear, FrameScrollCommit, FrameScrollPlan,
};
use crate::frame_surface::FrameSurface;
use crate::frame_types::FrameRect;
use crate::full_transcript_screen::{
    self, DetailDepth, FullDiffResolver, Projection, ProjectionBuild, ProjectionMeasurement, ProjectionRenderError,
    ViewportOffsetSelector, build_projection_for_depth_with_diff_resolver_interruptible,
    build_projection_for_depth_with_entry_actions_interruptible,
};
use crate::paint_plan::{FrameInvalidationError, FrameInvalidationRange, FrameInvalidationSet, PaintPlan};
use crate::render_request::{Reason, RenderRequestState};
use crate::retention_rebase::{RetentionIdentity, RetentionRebase};
use crate::source_preparation::{
    TranscriptPreparationSource, TranscriptPreparationState, prepare_full_transcript_viewport_source,
    prepare_full_transcript_viewport_source_interruptible, prepare_transcript_source,
    prepare_transcript_source_interruptible, prepare_transcript_source_omitting_entry,
    prepare_transcript_source_with_focused_entry,
};
use crate::terminal_diff::{FrameCommitResult, FrameSink, FrameSinkWriteResult};
use crate::tool_group_projection::{self, SummaryStyle};
use crate::transcript_blocks::{
    RawEntryClass, RowProvenance, Styles, ToolDetailRecord, ToolFallbackDisposition, TranscriptBlockKind,
    TranscriptEntry,
};
use crate::transcript_entry_log::AssistantSegmentsMut;
use crate::transcript_io::{self, FrameRecorder};
use crate::transcript_measure::{WalkResult, walk_text};
use crate::transcript_painter::{
    self, MeasuredHistoryOrigin, MeasuredResizeProjection, PreparedTranscriptSurfacePaint, PreparedVisibleLine,
    TranscriptPaintHost, TranscriptPainterError, preview_transcript_flow,
};
use crate::transcript_publication_rebase::{
    TranscriptPublicationRebaseHost, rebase_transcript_rewrite, settle_transcript_publication,
};
use crate::transcript_store::{
    self, EntryIdSet, RetentionPrefixTrim, TranscriptSourceRewriteMode, TranscriptStore, TranscriptStoreError,
    append_capped_within_capacity, entry_id_prefix_preserved,
};
use crate::viewport_runtime::{self, ViewportRuntimeHost, ViewportRuntimeState};
use crate::viewport_selection::{TailOffsetResolution, TailViewportPolicy, ViewportSelection};
#[cfg(test)]
use crate::viewport_selection::{TranscriptBuffer, VisibleTranscriptLine};
use crate::visual_layout::SkillTokenSpan;

mod constants;
pub use constants::RESUME_PUBLICATION_ROWS_PER_FRAME;
use constants::{
    CANCELLED_GLYPH, COMPLETED_GLYPH, DEFAULT_DIM_STYLE, DEFAULT_HINT_STYLE, DEFAULT_RED_STYLE, DEFAULT_RESET_STYLE,
    DEFAULT_SYSTEM_NOTICE_TEXT_STYLE, DEFAULT_WARNING_STYLE, DEFERRED_GLYPH, DENIED_GLYPH, UNKNOWN_GLYPH,
};

fn default_transcript_styles() -> Styles<'static> {
    Styles {
        system_notice_label_style: DEFAULT_SYSTEM_NOTICE_TEXT_STYLE.as_bytes(),
        system_notice_text_style: DEFAULT_SYSTEM_NOTICE_TEXT_STYLE.as_bytes(),
        reset_style: DEFAULT_RESET_STYLE.as_bytes(),
        dim_style: DEFAULT_DIM_STYLE.as_bytes(),
        red_style: DEFAULT_RED_STYLE.as_bytes(),
        cancelled_text_style: DEFAULT_HINT_STYLE.as_bytes(),
        notice_information_style: DEFAULT_SYSTEM_NOTICE_TEXT_STYLE.as_bytes(),
        notice_success_style: DEFAULT_SYSTEM_NOTICE_TEXT_STYLE.as_bytes(),
        notice_warning_style: DEFAULT_WARNING_STYLE.as_bytes(),
        notice_error_style: DEFAULT_RED_STYLE.as_bytes(),
        notice_cancelled_style: DEFAULT_WARNING_STYLE.as_bytes(),
        ..Styles::default()
    }
}

#[derive(Clone, Copy)]
struct LifecycleMarker<'a> {
    style: &'a [u8],
    glyph: &'static [u8],
}

fn lifecycle_marker(styles: Styles<'_>, kind: ToolOutcomeKind) -> LifecycleMarker<'_> {
    match kind {
        ToolOutcomeKind::Completed => LifecycleMarker {
            style: styles.system_notice_text_style,
            glyph: COMPLETED_GLYPH.as_bytes(),
        },
        ToolOutcomeKind::Failed => LifecycleMarker {
            style: styles.red_style,
            glyph: COMPLETED_GLYPH.as_bytes(),
        },
        ToolOutcomeKind::Denied => LifecycleMarker {
            style: styles.red_style,
            glyph: DENIED_GLYPH.as_bytes(),
        },
        ToolOutcomeKind::Cancelled => LifecycleMarker {
            style: styles.notice_warning_style,
            glyph: CANCELLED_GLYPH.as_bytes(),
        },
        ToolOutcomeKind::Deferred => LifecycleMarker {
            style: styles.notice_warning_style,
            glyph: DEFERRED_GLYPH.as_bytes(),
        },
        ToolOutcomeKind::Unknown => LifecycleMarker {
            style: styles.notice_warning_style,
            glyph: UNKNOWN_GLYPH.as_bytes(),
        },
    }
}

fn leading_sgr_prefix_end(text: &[u8]) -> usize {
    let mut index = 0;
    while index + 2 <= text.len() && text[index] == b'\x1b' && text[index + 1] == b'[' {
        let mut end = index + 2;
        while end < text.len() && !(0x40..=0x7e).contains(&text[end]) {
            end += 1;
        }
        if end == text.len() || text[end] != b'm' {
            break;
        }
        index = end + 1;
    }
    index
}

fn lifecycle_terminal_line(styles: Styles<'_>, kind: ToolOutcomeKind, summary: &[u8]) -> Vec<u8> {
    let marker = lifecycle_marker(styles, kind);
    let prefix_end = leading_sgr_prefix_end(summary);
    let has_marker = summary[prefix_end..].starts_with(COMPLETED_GLYPH.as_bytes());
    let cancelled = kind == ToolOutcomeKind::Cancelled;
    let text_style = if cancelled { styles.cancelled_text_style } else { b"" };
    let text_reset = if cancelled { styles.reset_style } else { b"" };
    let follow_up = if cancelled {
        b" \xc2\xb7 What can trogonai do differently?".as_slice()
    } else {
        b""
    };
    let mut line = Vec::with_capacity(summary.len() + 96);
    line.extend_from_slice(marker.style);
    line.extend_from_slice(marker.glyph);
    line.extend_from_slice(styles.reset_style);
    if has_marker {
        line.extend_from_slice(&summary[..prefix_end]);
        line.extend_from_slice(text_style);
        line.extend_from_slice(&summary[prefix_end + COMPLETED_GLYPH.len()..]);
    } else {
        line.push(b' ');
        line.extend_from_slice(text_style);
        line.extend_from_slice(summary);
    }
    line.extend_from_slice(text_reset);
    line.extend_from_slice(follow_up);
    line.push(b'\n');
    line
}

fn lifecycle_start_line(tool_name: Option<&str>) -> Vec<u8> {
    let tool_name = tool_name.unwrap_or("tool");
    let label = if COMPLETED_GLYPH.len() + 1 + tool_name.len() <= 512 {
        format!("{COMPLETED_GLYPH} {tool_name}")
    } else {
        format!("{COMPLETED_GLYPH} tool")
    };
    format!("{label}{DEFAULT_RESET_STYLE}\n").into_bytes()
}

fn lifecycle_line(text: &str) -> Vec<u8> {
    if text.ends_with('\n') {
        text.as_bytes().to_vec()
    } else {
        format!("{text}\n").into_bytes()
    }
}

fn lifecycle_fallback_line(styles: Styles<'_>, outcome: TurnPresentationOutcome, was_provisional: bool) -> Vec<u8> {
    match outcome {
        TurnPresentationOutcome::Completed => lifecycle_line(if was_provisional {
            "● Tool was not executed"
        } else {
            "● Tool completion was not reported"
        }),
        TurnPresentationOutcome::Interrupted => {
            lifecycle_terminal_line(styles, ToolOutcomeKind::Cancelled, b"Tool cancelled")
        }
        TurnPresentationOutcome::Failed => lifecycle_terminal_line(styles, ToolOutcomeKind::Failed, b"Tool failed"),
        TurnPresentationOutcome::Paused => lifecycle_line("● Tool state preserved for recovery"),
    }
}

fn lifecycle_fallback_disposition(
    outcome: TurnPresentationOutcome,
    was_provisional: bool,
) -> Option<ToolFallbackDisposition> {
    if outcome != TurnPresentationOutcome::Completed {
        return None;
    }
    Some(if was_provisional {
        ToolFallbackDisposition::NotExecuted
    } else {
        ToolFallbackDisposition::CompletionUnreported
    })
}

/// Formats one historical tool status using styles supplied by the active surface.
#[must_use]
pub fn format_historical_tool_status_line(styles: Styles<'_>, kind: ToolOutcomeKind, summary: &[u8]) -> Vec<u8> {
    lifecycle_terminal_line(styles, kind, summary)
}

fn format_duration_compact(duration: std::time::Duration) -> String {
    let total_seconds = duration.as_secs();
    if total_seconds < 60 {
        return format!("{total_seconds}s");
    }
    if total_seconds < 60 * 60 {
        return format!("{}m {}s", total_seconds / 60, total_seconds % 60);
    }
    format!(
        "{}h {:02}m",
        total_seconds / (60 * 60),
        (total_seconds % (60 * 60)) / 60
    )
}

fn format_turn_summary_line(summary: &TurnSummary) -> String {
    let mut line = format!("  {}", format_duration_compact(summary.duration));
    if let Some(progress) = trogonai_harness_output::activity::token_progress(summary.tokens) {
        line.push(' ');
        line.push_str(&progress);
    }
    line
}

/// Failure while rendering the visible full-transcript window.
#[derive(Debug, Error)]
pub enum FullTranscriptWindowError {
    /// The projection could not be built from the retained transcript.
    #[error(transparent)]
    Projection(#[from] TranscriptRuntimeError),
    /// The projection could not be walked into terminal rows.
    #[error(transparent)]
    Render(#[from] ProjectionRenderError),
}

/// Failure while mutating or committing transcript runtime state.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum TranscriptRuntimeError {
    /// Transcript state was mutated while a paint observation was active.
    #[error("transcript mutation attempted during paint")]
    PaintGuardViolated,
    /// An invalidation range used a zero or inverted row span.
    #[error("invalid frame invalidation range")]
    InvalidFrameInvalidationRange,
    /// The invalidation set could not accept another range.
    #[error(transparent)]
    Invalidation(#[from] FrameInvalidationError),
    /// Retained transcript mutation failed.
    #[error(transparent)]
    Store(#[from] TranscriptStoreError),
    /// Command-output admission failed.
    #[error(transparent)]
    CommandOutput(#[from] CommandOutputRuntimeError),
    /// The scroll plan disagreed with prepared transcript facts.
    #[error("invalid frame scroll plan")]
    InvalidFrameScrollPlan,
    /// Transition target resolution or sealing failed.
    #[error("invalid transcript transition")]
    InvalidTranscriptTransition,
    /// Surface preparation failed.
    #[error(transparent)]
    Painter(#[from] TranscriptPainterError),
    /// Full-transcript projection failed.
    #[error(transparent)]
    Projection(#[from] full_transcript_screen::ProjectionError),
    /// A progress or terminal event named no admitted lifecycle.
    #[error("tool lifecycle identity is unknown")]
    UnknownToolLifecycleIdentity,
    /// An authoritative identity was already occupied during reconciliation.
    #[error("tool lifecycle reconciliation collides with an existing identity")]
    LifecycleReconciliationCollision,
    /// A turn-finished event used the reserved zero identity.
    #[error("turn identity must be nonzero")]
    InvalidTurnId,
    /// A tool-detail row was missing for the requested entry.
    #[error("tool detail is missing for the requested entry")]
    MissingToolDetail,
    /// A full-transcript page snapshot exceeded the clone budget.
    #[error("full transcript page snapshot is too large")]
    FullTranscriptPageSnapshotTooLarge,
    /// A full-transcript page worker is already running.
    #[error("full transcript page worker is busy")]
    FullTranscriptPageWorkerBusy,
    /// A full-transcript page worker failed to start.
    #[error("full transcript page worker failed to start")]
    FullTranscriptPageWorkerSpawnFailed,
    /// A full-transcript window worker is already running.
    #[error("full transcript window worker is busy")]
    FullTranscriptWindowWorkerBusy,
    /// A full-transcript window worker failed to start.
    #[error("full transcript window worker failed to start")]
    FullTranscriptWindowWorkerSpawnFailed,
}

/// How closing full transcript should restore the primary transcript band.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FullTranscriptPrimaryRestore {
    /// Transcript content changed while full transcript was open.
    Changed,
    /// Content changed and terminal geometry needs repair.
    ChangedResized,
    /// Content and geometry still match the opening snapshot.
    Exact,
    /// Content is unchanged but terminal geometry needs repair.
    Resized,
}

/// Owned text from the currently visible transcript viewport.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VisibleTranscriptSnapshot {
    /// Visible terminal text.
    pub text: Vec<u8>,
    /// Terminal rows used to produce the snapshot.
    pub terminal_rows: u16,
    /// Terminal columns used to produce the snapshot.
    pub terminal_cols: u16,
    /// Whether the snapshot contains the complete requested viewport.
    pub complete: bool,
}

/// Progress through a delayed resize observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResizeObservationPhase {
    /// The resize is still being observed.
    Live,
    /// A stable measurement exists but its delay has not elapsed.
    SettlePending,
    /// A terminal reset has been queued.
    ResetQueued,
}

/// Result of measuring terminal-history movement during resize.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResizeObservationResult {
    /// No result is available yet.
    Awaiting,
    /// Signed terminal-history row movement.
    Measured(i32),
    /// The terminal could not provide a measurement.
    Unavailable,
}

/// One terminal resize measurement and its settlement state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResizeObservation {
    /// Layout being observed.
    pub layout: Layout,
    /// Earliest Unix millisecond at which the observation may be applied.
    pub apply_after_ms: i64,
    /// Expected terminal row, when one was available.
    pub expected_row: Option<u32>,
    /// Current measurement result.
    pub result: ResizeObservationResult,
    /// Current settlement phase.
    pub phase: ResizeObservationPhase,
}

/// Stability of the transcript projection retained after a frame commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptCommitDiagnosticState {
    /// No committed projection is usable.
    Invalid,
    /// The committed projection is stable.
    Stable,
    /// A partially committed projection is being recovered.
    Recovering,
}

/// Read-only diagnostic projection of transcript commit state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TranscriptCommitDiagnostic {
    /// Current stability state.
    pub state: TranscriptCommitDiagnosticState,
    /// First retained source line for a stable projection.
    pub stable_start_line: Option<usize>,
    /// Visual offset of the retained projection.
    pub visual_offset: u32,
    /// Layout identity associated with the projection.
    pub layout_id: u64,
    /// Inline rows still awaiting commitment.
    pub remaining_inline_rows: u32,
    /// Physical scroll rows observed beyond the planned movement.
    pub remaining_unplanned_scroll_rows: u16,
}

impl Default for TranscriptCommitDiagnostic {
    fn default() -> Self {
        Self {
            state: TranscriptCommitDiagnosticState::Invalid,
            stable_start_line: None,
            visual_offset: 0,
            layout_id: 0,
            remaining_inline_rows: 0,
            remaining_unplanned_scroll_rows: 0,
        }
    }
}

/// Facts used to turn a prepared transcript delta into terminal scrolling.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TranscriptScrollFacts {
    /// Visual offset before the transition.
    pub source_visual_offset: u32,
    /// Visual offset after the transition.
    pub target_visual_offset: u32,
    /// Rows introduced by width-dependent reflow.
    pub resize_reflow_rows: u16,
    /// Semantic rows introduced by source growth.
    pub semantic_rows: u32,
    /// Semantic rows that may advance this projection.
    pub semantic_progress_rows: u32,
    /// Physical rows planned for this frame.
    pub planned_rows: u16,
    /// Whether source and target share a compatible prefix.
    pub source_compatible: bool,
    /// Whether geometry requires projection rebasing.
    pub geometry_rebase: bool,
    /// Whether recovery requires projection rebasing.
    pub recovery_rebase: bool,
    /// Whether semantic progress is compatible with recovery state.
    pub recovery_progress_compatible: bool,
    /// Whether recovery tracks semantic progress separately.
    pub recovery_tracks_semantic_progress: bool,
    /// Whether recovery projection is deferred.
    pub recovery_projection_deferred: bool,
    /// Whether mutable rows prevented final history release.
    pub finality_hold: bool,
    /// Whether a committed publication projection must be restored or held.
    pub publication_hold: PublicationHold,
}

/// How committed publication projections participate in scroll planning.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PublicationHold {
    /// No publication hold is active.
    #[default]
    None,
    /// Restore the committed publication projection before advancing history.
    Restore,
    /// Hold finality while publication entries remain above the history floor.
    Finality,
}

/// Prepared full-transcript surface paint bundle.
#[derive(Clone, Debug)]
pub struct FullTranscriptSurfacePaint {
    /// Viewport source used for painting.
    pub source: TranscriptPreparationSource,
    /// Prepared surface paint for the selected area.
    pub prepared: PreparedTranscriptSurfacePaint,
}

impl FullTranscriptSurfacePaint {
    /// Returns the viewport source used for painting.
    #[must_use]
    pub const fn source(&self) -> &TranscriptPreparationSource {
        &self.source
    }
}

/// Stable committed transcript projection retained across frames.
#[derive(Clone, Debug)]
pub struct CommittedTranscriptAnchor {
    /// Viewport selection committed with the current flow.
    pub selection: ViewportSelection,
    /// Visual offset of the committed selection.
    pub visual_offset: u32,
    /// History-floor visual offset retained across appends.
    pub history_visual_offset: u32,
    /// Total visual rows in the committed flow.
    pub total_visual_rows: u32,
    /// Committed transcript bytes.
    pub flow: Vec<u8>,
    /// Whether the committed flow exactly describes the physical transcript rows.
    pub flow_materialized: bool,
    /// One-based cursor row.
    pub cursor_row: u16,
    /// One-based cursor column.
    pub cursor_col: u16,
    /// Last occupied physical row.
    pub occupied_last_row: u16,
    /// Whether the last occupied row is blank.
    pub occupied_last_row_blank: bool,
    /// Layout identity associated with the commit.
    pub layout_id: u64,
    /// Measured origin retained with the commit.
    pub measured_history_origin: Option<MeasuredHistoryOrigin>,
    /// Provenance attached to physical rows.
    pub row_provenance: Vec<RowProvenance>,
    /// Whether normal-buffer recovery is still pending.
    pub normal_buffer_recovery_pending: bool,
    /// Whether history still needs to catch up to the viewport.
    pub history_catchup_pending: bool,
}

/// Partial-commit debt retained while recovering a transition.
#[derive(Clone, Debug)]
pub struct TranscriptRecoveryReceipt {
    /// Accepted visual offset from the attempted frame.
    pub accepted_visual_offset: u32,
    /// Accepted history visual offset.
    pub accepted_history_visual_offset: u32,
    /// Visual offset attempted by the frame.
    pub attempt_visual_offset: u32,
    /// Total visual rows at the attempted endpoint.
    pub attempt_total_visual_rows: u32,
    /// Materialized visual offset.
    pub materialized_visual_offset: u32,
    /// Materialized visual rows.
    pub materialized_visual_rows: u16,
    /// Materialized flow length when known.
    pub materialized_flow_len: Option<usize>,
    /// Remaining resize-reflow rows.
    pub remaining_resize_reflow_rows: u16,
    /// Remaining semantic rows.
    pub remaining_semantic_rows: u32,
    /// Remaining semantic progress rows.
    pub remaining_semantic_progress_rows: u32,
    /// Physical rows beyond the planned movement.
    pub remaining_unplanned_scroll_rows: u16,
    /// Columns at the attempted frame.
    pub attempt_cols: u16,
    /// Resize history delta observed during the attempt.
    pub attempt_resize_history_row_delta: Option<i32>,
    /// Whether resize history committed on the attempt.
    pub attempt_resize_history_committed: bool,
    /// Whether projection rebasing is still pending.
    pub projection_rebase_pending: bool,
    /// Whether recovery tracks semantic progress separately.
    pub tracks_semantic_progress: bool,
    /// Flow bytes associated with recovery.
    pub flow: Vec<u8>,
    /// Whether `flow` is owned by this receipt.
    pub flow_owned: bool,
    /// Presentation resume bytes.
    pub presentation_resume_bytes: Vec<u8>,
    /// Pending wrap state for presentation resume.
    pub presentation_pending_wrap: bool,
    /// Whether presentation resume state is valid.
    pub presentation_valid: bool,
    /// Materialized cursor row.
    pub cursor_row: u16,
    /// Materialized cursor column.
    pub cursor_col: u16,
    /// Whether document append committed on the attempt.
    pub document_append_committed: bool,
    /// Measured history origin retained with recovery.
    pub measured_history_origin: Option<MeasuredHistoryOrigin>,
    /// Row provenance retained with recovery.
    pub row_provenance: Vec<RowProvenance>,
    /// Whether normal-buffer recovery is still pending.
    pub normal_buffer_recovery_pending: bool,
}

/// Committed transcript stability state.
#[derive(Clone, Debug, Default)]
pub enum TranscriptCommitState {
    /// No committed projection is usable.
    #[default]
    Invalid,
    /// A stable committed projection is retained.
    Stable(CommittedTranscriptAnchor),
    /// A partially committed projection is being recovered.
    Recovering(TranscriptRecoveryReceipt),
}

/// Endpoint materialized by a transition attempt.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaterializedEndpoint {
    /// Visual offset at the endpoint.
    pub visual_offset: u32,
    /// Visual rows at the endpoint.
    pub visual_rows: u16,
    /// Flow length at the endpoint.
    pub flow_len: Option<usize>,
    /// Cursor row at the endpoint.
    pub cursor_row: u16,
    /// Cursor column at the endpoint.
    pub cursor_col: u16,
}

/// Rows accepted from one scroll plan reconciliation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AcceptedTranscriptRows {
    /// Accepted rows caused by width reflow.
    pub resize_reflow_rows: u16,
    /// Accepted semantic rows.
    pub semantic_rows: u32,
    /// Accepted rows that advance semantic publication.
    pub semantic_progress_rows: u32,
}

/// Commit outcome for one transition attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TranscriptTransitionCommit {
    accepted: AcceptedTranscriptRows,
    remaining_resize_reflow_rows: u16,
    remaining_semantic_rows: u32,
    remaining_semantic_progress_rows: u32,
    remaining_unplanned_scroll_rows: u16,
    complete: bool,
    stable: bool,
    committed_measured_history_origin: Option<MeasuredHistoryOrigin>,
}

/// Recovery endpoint derived from a transition commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TranscriptRecoveryCommit {
    accepted_visual_offset: u32,
    accepted_history_visual_offset: u32,
    materialized_visual_offset: u32,
    materialized_visual_rows: u16,
    materialized_flow_len: Option<usize>,
    materialized_cursor_row: u16,
    materialized_cursor_col: u16,
    document_append_committed: bool,
}

/// Sealed per-frame transcript transition.
#[derive(Debug)]
pub struct TranscriptTransition {
    /// Scroll plan associated with the transition.
    pub scroll_plan: FrameScrollPlan,
    /// Document append emitted by the transition.
    pub document_append: FrameDocumentAppend,
    /// Whether history settlement still needs a follow-up frame.
    pub history_settle_pending: bool,
    /// Owned wire bytes backing `document_append` when allocated.
    pub document_append_bytes: Vec<u8>,
    /// Resize-reflow rows planned for the frame.
    pub resize_reflow_rows: u16,
    /// Semantic rows planned for the frame.
    pub semantic_rows: u32,
    /// Semantic progress rows planned for the frame.
    pub semantic_progress_rows: u32,
    /// Whether recovery requires projection rebasing.
    pub recovery_rebase: bool,
    /// Whether recovery progress remains compatible.
    pub recovery_progress_compatible: bool,
    /// Whether recovery tracks semantic progress separately.
    pub recovery_tracks_semantic_progress: bool,
    /// Whether recovery projection was deferred.
    pub recovery_projection_deferred: bool,
    /// Whether the frame paints or retains the transcript body.
    pub body_disposition: TranscriptBodyDisposition,
    /// Target flow bytes.
    pub target_flow: Vec<u8>,
    /// Whether `target_flow` is owned by this transition.
    pub target_flow_owned: bool,
    /// Presentation resume bytes.
    pub presentation_resume_bytes: Vec<u8>,
    /// Pending wrap state for presentation resume.
    pub presentation_pending_wrap: bool,
    /// Whether presentation resume state is valid.
    pub presentation_valid: bool,
    /// Target transcript cache bytes.
    pub target_cache: Vec<u8>,
    /// Whether the cache matches the prior cache without replacement.
    pub target_cache_unchanged: bool,
    /// Whether the cache starts at the document origin.
    pub target_cache_origin_untrimmed: bool,
    /// Folded summary indices in the target source.
    pub folded_summary_indices: Vec<usize>,
    /// Layout committed with the transition.
    pub target_layout: CommittedLayoutSnapshot,
    /// Target viewport selection.
    pub selection: ViewportSelection,
    /// Target visual offset.
    pub visual_offset: u32,
    /// Target history visual offset.
    pub history_visual_offset: u32,
    /// Source endpoint visual offset.
    pub source_endpoint_visual_offset: u32,
    /// Total visual rows in the target flow.
    pub total_visual_rows: u32,
    /// Materialized endpoint including append.
    pub materialized: MaterializedEndpoint,
    /// Materialized endpoint without append.
    pub materialized_without_append: MaterializedEndpoint,
    /// Target cursor row.
    pub cursor_row: u16,
    /// Target cursor column.
    pub cursor_col: u16,
    /// Whether the final line is replaceable.
    pub replaceable_last_line: bool,
    /// Byte offset of replaceable content.
    pub replaceable_start: usize,
    /// First row occupied by replaceable content.
    pub replaceable_row: u16,
    /// Whether this selection should be logged.
    pub trace_transcript_frame: bool,
    /// Visible row budget attached to trace logging.
    pub trace_visible_rows: u16,
    /// Measured history origin retained with the transition.
    pub measured_history_origin: Option<MeasuredHistoryOrigin>,
    /// Row provenance retained with the transition.
    pub row_provenance: Vec<RowProvenance>,
    /// Source identity retained with the transition.
    pub retention_identity: RetentionIdentity,
    /// Whether normal-buffer recovery is still pending.
    pub normal_buffer_recovery_pending: bool,
    /// Whether history still needs to catch up to the viewport.
    pub history_catchup_pending: bool,
    /// Whether the transition has already been consumed.
    pub consumed: bool,
}

impl Drop for TranscriptTransition {
    fn drop(&mut self) {
        self.document_append_bytes.clear();
        self.presentation_resume_bytes.clear();
        self.target_cache.clear();
        self.folded_summary_indices.clear();
        self.row_provenance.clear();
        if self.target_flow_owned {
            self.target_flow.clear();
        }
    }
}

/// Resolved transition target for one frame.
#[derive(Clone, Debug)]
pub struct ResolvedTranscriptTarget {
    /// Resolved target geometry and disposition.
    pub target: TransitionTarget,
    /// Layout targeted by the frame.
    pub target_layout: CommittedLayoutSnapshot,
    /// Scroll plan for the frame.
    pub scroll_plan: FrameScrollPlan,
    /// Scroll facts used to resolve the target.
    pub scroll_facts: TranscriptScrollFacts,
    /// Rows accepted by the scroll plan.
    pub accepted: AcceptedTranscriptRows,
    /// Source endpoint cursor row before resolution.
    pub source_endpoint_cursor_row: u16,
    /// Source endpoint cursor column before resolution.
    pub source_endpoint_cursor_col: u16,
    /// Whether a destructive invalidation intersects the transcript.
    pub destructive_invalidation: bool,
    /// Whether activity overlays transcript rows.
    pub activity_overlay_active: bool,
    /// Whether the source borrows the pending resume flow.
    pub borrows_pending_resume: bool,
}

/// Frame conditions that affect transition-target resolution.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TranscriptTargetConditions {
    /// Whether a destructive invalidation intersects the transcript.
    pub destructive_invalidation: bool,
    /// Whether activity overlays transcript rows.
    pub activity_overlay_active: bool,
}

/// Frame conditions that affect transcript-transition planning.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TranscriptTransitionConditions {
    /// Whether the footer reservation changed.
    pub footer_reservation_changed: bool,
    /// Whether displaced footer history must be replayed.
    pub replay_displaced_footer_history: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TransitionTargetFrame {
    layout: CommittedLayoutSnapshot,
    scroll_plan: FrameScrollPlan,
    projection_area: FrameRect,
}

impl TransitionTargetFrame {
    fn new(layout: CommittedLayoutSnapshot, scroll_plan: FrameScrollPlan) -> Self {
        Self {
            projection_area: layout.transcript_area,
            layout,
            scroll_plan,
        }
    }

    fn with_projection_area(mut self, projection_area: FrameRect) -> Self {
        self.projection_area = projection_area;
        self
    }
}

impl ResolvedTranscriptTarget {
    /// Returns the resolved viewport selection.
    #[must_use]
    pub const fn selection(&self) -> ViewportSelection {
        self.target.selection
    }

    /// Returns the resolved cursor row.
    #[must_use]
    pub const fn cursor_row(&self) -> u16 {
        self.target.cursor_row
    }

    /// Returns the resolved cursor column.
    #[must_use]
    pub const fn cursor_col(&self) -> u16 {
        self.target.cursor_col
    }

    /// Returns whether the frame paints or retains the transcript body.
    #[must_use]
    pub const fn body_disposition(&self) -> TranscriptBodyDisposition {
        self.target.body_disposition
    }

    /// Returns the physical transcript rows occupied by the resolved selection.
    #[must_use]
    pub fn occupied_transcript_rows(&self) -> u16 {
        let area = self.target_layout.transcript_area;
        if area.is_empty() || self.target.selection.last_visible_row < area.top {
            return 0;
        }
        self.target.selection.last_visible_row - area.top + 1
    }

    /// Applies the resolved target to a paint plan.
    pub fn apply_to_paint_plan(&self, plan: &mut PaintPlan) {
        plan.viewport = self.target.selection;
        if let Some(cursor) = plan.cursor_target.as_mut() {
            cursor.row = self.target.cursor_row;
            cursor.col = self.target.cursor_col;
        }
    }
}

/// Transition target selected for one frame.
#[derive(Clone, Debug)]
pub struct TransitionTarget {
    /// Whether the frame paints or retains the transcript body.
    pub body_disposition: TranscriptBodyDisposition,
    /// Target viewport selection.
    pub selection: ViewportSelection,
    /// Target visual offset.
    pub visual_offset: u32,
    /// Target history visual offset.
    pub history_visual_offset: u32,
    /// Source endpoint visual offset.
    pub source_endpoint_visual_offset: u32,
    /// Total visual rows in the target flow.
    pub total_visual_rows: u32,
    /// Target cursor row.
    pub cursor_row: u16,
    /// Target cursor column.
    pub cursor_col: u16,
    /// Measured history origin retained with the target.
    pub measured_history_origin: Option<MeasuredHistoryOrigin>,
    /// Whether normal-buffer recovery is still pending.
    pub normal_buffer_recovery_pending: bool,
    /// Whether history still needs to catch up to the viewport.
    pub history_catchup_pending: bool,
    /// Staged flow end when projection was staged.
    pub staged_flow_end: Option<usize>,
    /// Whether a staged projection was applied.
    pub projection_staged: bool,
    /// Whether release was withheld and staged in place.
    pub hold_staged: bool,
}

/// One exact committed history range that can be replayed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TransitionHistoryReplay {
    flow_start: usize,
    flow_end: usize,
    clear_rows: u16,
}

/// Internal append base for document-append planning.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TransitionAppendBase {
    flow_len: usize,
    history_replay: Option<TransitionHistoryReplay>,
    visual_offset: u32,
    visual_rows: u16,
    cursor_row: u16,
    cursor_col: u16,
}

/// History endpoint that one planned append can actually materialize.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PlannedHistoryMaterialization {
    visual_offset: u32,
    normal_buffer_recovery_pending: bool,
}

/// Materialized projection used while planning scroll rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MaterializedTranscriptProjection {
    raw_flow_exact: bool,
    visual_rows: u16,
}

/// Distance moved by one full-transcript scroll action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FullTranscriptScrollUnit {
    /// Move by the fixed mouse-wheel distance.
    Wheel,
    /// Move by the current transcript viewport height.
    Page,
}

/// Restorable full-transcript presentation viewport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FullTranscriptViewportSnapshot {
    /// Active presentation depth.
    pub depth: TranscriptDepth,
    /// Selected visual offset.
    pub scroll_rows: u32,
    /// Whether new content keeps the viewport at the tail.
    pub follow_tail: bool,
    /// Stable transcript entry used as the viewport anchor.
    pub anchor_entry_id: Option<u32>,
    /// Whether the anchor must be resolved on the next projection.
    pub anchor_pending: bool,
    /// Stable entry containing the current viewport bookmark.
    pub bookmark_entry_id: Option<u32>,
    /// Visual rows from the bookmarked entry.
    pub bookmark_intra_row: u32,
    /// Whether the bookmark must be resolved on the next projection.
    pub bookmark_pending: bool,
    /// Width at which the bookmark was measured.
    pub projection_cols: Option<u16>,
    /// Row count at which the bookmark was measured.
    pub projection_total_rows: Option<u32>,
}

impl Default for FullTranscriptViewportSnapshot {
    fn default() -> Self {
        Self {
            depth: TranscriptDepth::Inline,
            scroll_rows: 0,
            follow_tail: true,
            anchor_entry_id: None,
            anchor_pending: false,
            bookmark_entry_id: None,
            bookmark_intra_row: 0,
            bookmark_pending: false,
            projection_cols: None,
            projection_total_rows: None,
        }
    }
}

impl FullTranscriptViewportSnapshot {
    pub(crate) fn into_state(self) -> TranscriptState {
        TranscriptState {
            depth: self.depth,
            scroll_rows: self.scroll_rows,
            follow_tail: self.follow_tail,
            anchor_entry: self.anchor_entry_id.map(EntryId::new),
            anchor_pending: self.anchor_pending,
            bookmark_entry: self.bookmark_entry_id.map(EntryId::new),
            bookmark_intra_row: self.bookmark_intra_row,
            bookmark_pending: self.bookmark_pending,
            projection_cols: self.projection_cols,
            projection_total_rows: self.projection_total_rows,
        }
    }

    pub(crate) fn from_state(state: TranscriptState) -> Self {
        Self {
            depth: state.depth,
            scroll_rows: state.scroll_rows,
            follow_tail: state.follow_tail,
            anchor_entry_id: state.anchor_entry.map(EntryId::get),
            anchor_pending: state.anchor_pending,
            bookmark_entry_id: state.bookmark_entry.map(EntryId::get),
            bookmark_intra_row: state.bookmark_intra_row,
            bookmark_pending: state.bookmark_pending,
            projection_cols: state.projection_cols,
            projection_total_rows: state.projection_total_rows,
        }
    }
}

struct ProjectionViewportSelector<'a> {
    viewport: &'a mut FullTranscriptViewportSnapshot,
}

impl ViewportOffsetSelector for ProjectionViewportSelector<'_> {
    fn select_offset(&mut self, measurement: &ProjectionMeasurement, visible_rows: u16) -> u32 {
        let item_rows = measurement
            .item_rows
            .iter()
            .map(|item| ItemRow {
                entry: EntryId::new(item.entry_id),
                row: item.row,
            })
            .collect::<Vec<_>>();
        let selection = self
            .viewport
            .into_state()
            .prepare_measurement(measurement.total_rows)
            .select_visual_offset(measurement.total_rows, visible_rows, &item_rows);
        *self.viewport = FullTranscriptViewportSnapshot::from_state(selection.state);
        selection.offset
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum ProjectionCacheDirty {
    #[default]
    Clean,
    All,
    Entry {
        id: u32,
        index: usize,
    },
}

impl ProjectionCacheDirty {
    fn mark_entry(&mut self, entry_id: u32, entry_index: usize) {
        *self = match *self {
            Self::Clean => Self::Entry {
                id: entry_id,
                index: entry_index,
            },
            Self::All => Self::All,
            Self::Entry { id, index } if entry_index >= index => Self::Entry { id, index },
            Self::Entry { .. } => Self::Entry {
                id: entry_id,
                index: entry_index,
            },
        };
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FullDiffResolverIdentity(usize);

impl FullDiffResolverIdentity {
    fn of(resolver: Option<&dyn FullDiffResolver>) -> Option<Self> {
        resolver.map(|value| Self(std::ptr::from_ref(value).cast::<()>() as usize))
    }
}

#[derive(Debug)]
struct CachedFullTranscriptProjection {
    projection: Projection,
    content_revision: u64,
    entry_count: usize,
    prefix_last_entry_id: Option<u32>,
    cols: u16,
    resolver: Option<FullDiffResolverIdentity>,
    dirty: ProjectionCacheDirty,
}

impl CachedFullTranscriptProjection {
    fn matches(&self, content_revision: u64, cols: u16, resolver: Option<FullDiffResolverIdentity>) -> bool {
        self.content_revision == content_revision
            && self.cols == cols
            && same_full_diff_resolver(self.resolver, resolver)
    }
}

#[derive(Debug)]
struct ProjectionCacheSet {
    entries: [Option<CachedFullTranscriptProjection>; ProjectionCacheSet::CAPACITY],
    next_replacement: usize,
}

impl Default for ProjectionCacheSet {
    fn default() -> Self {
        Self {
            entries: std::array::from_fn(|_| None),
            next_replacement: 0,
        }
    }
}

impl ProjectionCacheSet {
    const CAPACITY: usize = 4;

    fn mark_dirty_from(&mut self, entry_id: u32, entry_index: usize) {
        for cached in self.entries.iter_mut().flatten() {
            cached.dirty.mark_entry(entry_id, entry_index);
        }
    }

    fn mark_dirty_all(&mut self) {
        for cached in self.entries.iter_mut().flatten() {
            cached.dirty = ProjectionCacheDirty::All;
        }
    }

    fn find(&self, content_revision: u64, cols: u16, resolver: Option<FullDiffResolverIdentity>) -> Option<usize> {
        self.entries.iter().position(|entry| {
            entry
                .as_ref()
                .is_some_and(|cached| cached.matches(content_revision, cols, resolver))
        })
    }

    fn incremental_candidate(&self, cols: u16, resolver: Option<FullDiffResolverIdentity>) -> Option<usize> {
        self.entries.iter().position(|entry| {
            entry.as_ref().is_some_and(|cached| {
                cached.cols == cols
                    && same_full_diff_resolver(cached.resolver, resolver)
                    && matches!(cached.dirty, ProjectionCacheDirty::Entry { .. })
            })
        })
    }

    fn insert(&mut self, replacement: CachedFullTranscriptProjection) -> usize {
        let index = self.entries.iter().position(Option::is_none).unwrap_or_else(|| {
            let index = self.next_replacement;
            self.next_replacement = (self.next_replacement + 1) % self.entries.len();
            index
        });
        self.entries[index] = Some(replacement);
        index
    }
}

fn same_full_diff_resolver(lhs: Option<FullDiffResolverIdentity>, rhs: Option<FullDiffResolverIdentity>) -> bool {
    lhs == rhs
}

#[derive(Debug)]
struct CachedFullTranscriptRelationships {
    projection: tool_group_projection::Projection,
    content_revision: u64,
    entry_count: usize,
    prefix_last_entry_id: Option<u32>,
    dirty: ProjectionCacheDirty,
}

#[derive(Debug, Default)]
struct FullTranscriptRelationshipCache {
    cached: Option<CachedFullTranscriptRelationships>,
}

impl FullTranscriptRelationshipCache {
    fn mark_dirty_from(&mut self, entry_id: u32, entry_index: usize) {
        if let Some(cached) = &mut self.cached {
            cached.dirty.mark_entry(entry_id, entry_index);
        }
    }

    fn mark_dirty_all(&mut self) {
        if let Some(cached) = &mut self.cached {
            cached.dirty = ProjectionCacheDirty::All;
        }
    }
}

#[derive(Clone, Debug)]
struct CachedCompactTranscriptSource {
    source: TranscriptPreparationSource,
    content_revision: u64,
    columns: u16,
    presentation_mode: PresentationMode,
    collapse_tool_calls: bool,
    has_committed_frame: bool,
}

#[derive(Debug, Default)]
#[doc(hidden)]
pub struct CompactTranscriptSourceCache {
    entries: [Option<CachedCompactTranscriptSource>; Self::CAPACITY],
    next_replacement: usize,
}

impl CompactTranscriptSourceCache {
    const CAPACITY: usize = 4;

    fn find(
        &mut self,
        content_revision: u64,
        columns: u16,
        presentation_mode: PresentationMode,
        collapse_tool_calls: bool,
        has_committed_frame: bool,
    ) -> Option<&mut TranscriptPreparationSource> {
        self.entries.iter_mut().find_map(|entry| {
            let cached = entry.as_mut()?;
            (cached.content_revision == content_revision
                && cached.columns == columns
                && cached.presentation_mode == presentation_mode
                && cached.collapse_tool_calls == collapse_tool_calls
                && cached.has_committed_frame == has_committed_frame)
                .then_some(&mut cached.source)
        })
    }

    fn insert(&mut self, replacement: CachedCompactTranscriptSource) -> &mut TranscriptPreparationSource {
        let index = self.entries.iter().position(Option::is_none).unwrap_or_else(|| {
            let index = self.next_replacement;
            self.next_replacement = (self.next_replacement + 1) % Self::CAPACITY;
            index
        });
        self.entries[index] = Some(replacement);
        &mut self.entries[index]
            .as_mut()
            .expect("compact source cache entry was inserted")
            .source
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Default)]
#[doc(hidden)]
pub struct FullTranscriptProjectionCache {
    review: ProjectionCacheSet,
    full: ProjectionCacheSet,
    relationships: FullTranscriptRelationshipCache,
}

fn entry_prefix_boundary_id(entries: &[TranscriptEntry], entry_count: usize) -> Option<u32> {
    entry_count
        .checked_sub(1)
        .filter(|_| entry_count <= entries.len())
        .map(|index| entries[index].id())
}

fn cached_entry_prefix_matches(
    entries: &[TranscriptEntry],
    entry_count: usize,
    prefix_last_entry_id: Option<u32>,
) -> bool {
    entry_count <= entries.len() && entry_prefix_boundary_id(entries, entry_count) == prefix_last_entry_id
}

fn full_transcript_recovery_predecessor_start_line(
    provenance: &[crate::transcript_blocks::LineProvenance],
    target_entry_id: u32,
) -> Option<usize> {
    let mut candidate_entry_id = None;
    let mut candidate_start_line = None;
    for (line_index, source) in provenance.iter().enumerate() {
        let entry_id = match source {
            crate::transcript_blocks::LineProvenance::Entry { entry_id, .. } => *entry_id,
            crate::transcript_blocks::LineProvenance::FoldedCommandOutput {
                entry_id: Some(entry_id),
                ..
            } => *entry_id,
            crate::transcript_blocks::LineProvenance::BlockSeparator
            | crate::transcript_blocks::LineProvenance::BoundaryBlank
            | crate::transcript_blocks::LineProvenance::CappedContinuation
            | crate::transcript_blocks::LineProvenance::FoldedCommandOutput { entry_id: None, .. }
            | crate::transcript_blocks::LineProvenance::Unattributed
            | crate::transcript_blocks::LineProvenance::EmptyTranscript => continue,
        };
        if entry_id <= target_entry_id && candidate_entry_id.is_none_or(|candidate| entry_id > candidate) {
            candidate_entry_id = Some(entry_id);
            candidate_start_line = Some(line_index);
        }
    }
    candidate_start_line
}

fn structured_rewrite_preserve_blocker(
    layout: Layout,
    resize_history_row_delta: Option<i32>,
    committed: CommittedLayoutSnapshot,
    anchor: &CommittedTranscriptAnchor,
    rendered_flow: &[u8],
) -> Option<&'static str> {
    if anchor.flow.is_empty() {
        return Some("empty_anchor");
    }
    if rendered_flow.is_empty() {
        return Some("empty_rendered_flow");
    }
    if resize_history_row_delta.is_some() {
        return Some("resize_history_pending");
    }
    if layout.cols() == 0 || layout.rows() == 0 {
        return Some("empty_runtime_layout");
    }
    if anchor.layout_id != committed.layout_id {
        return Some("layout_epoch_mismatch");
    }
    if committed.terminal_cols == 0 || committed.terminal_rows == 0 {
        return Some("empty_committed_geometry");
    }
    if committed.terminal_cols != layout.cols() || committed.terminal_rows != layout.rows() {
        return Some("geometry_changed");
    }
    if committed.transcript_area.is_empty() {
        return Some("empty_transcript_area");
    }
    if anchor.visual_offset > anchor.total_visual_rows {
        return Some("invalid_visual_offset");
    }
    if anchor.history_visual_offset > anchor.total_visual_rows {
        return Some("invalid_history_visual_offset");
    }
    None
}

/// Transcript runtime state.
///
/// The retained-entry slice delegates to [`TranscriptStore`], which already
/// owns the corresponding rendering cache and retention invariants.
#[derive(Debug)]
pub struct TranscriptRuntime {
    /// Active terminal layout.
    pub layout: Layout,
    /// Retained semantic entries and compact transcript cache.
    pub store: TranscriptStore,
    /// Viewport geometry and last-visible transcript facts.
    pub viewport: ViewportRuntimeState,
    /// Layout committed with the previous frame.
    pub committed_frame_layout: CommittedLayoutSnapshot,
    /// Stable, recovering, or invalid commit state.
    pub transcript_commit_state: TranscriptCommitState,
    /// Identity captured with the current committed inline source.
    pub committed_retention_identity: RetentionIdentity,
    /// Whether at least one frame has committed.
    pub has_committed_frame: bool,
    /// Whether a terminal reset is pending.
    pub terminal_reset_pending: bool,
    /// Whether terminal dimensions are invalid.
    pub terminal_dimensions_invalid: bool,
    /// Pending resize observation, when one exists.
    pub pending_resize_observation: Option<ResizeObservation>,
    /// Signed history-row delta requested by a resize.
    pub resize_history_row_delta: Option<i32>,
    /// Whether a resize is holding the bottom transcript row.
    pub resize_bottom_anchor_pending: bool,
    /// Render-request scheduling state.
    pub render_requests: RenderRequestState,
    /// Frame invalidations recorded outside render requests.
    pub frame_invalidations: FrameInvalidationSet,
    /// Whether the transcript band needs repainting.
    pub transcript_band_dirty: bool,
    /// Whether transcript content has been painted at least once.
    pub has_painted_transcript: bool,
    /// Whether a paint observation window is active.
    pub painting: bool,
    /// Whether shimmer presentation is active.
    pub shimmer_active: bool,
    /// Whether shimmer presentation occupies an overlay.
    pub shimmer_is_overlay: bool,
    /// Paint-selection trace retained between frames.
    pub paint_trace: transcript_painter::TranscriptPaintTrace,
    /// Finality-gated release policy.
    pub transcript_release: TranscriptReleaseState,
    /// Active transcript presentation depth.
    pub transcript_depth: TranscriptDepth,
    /// Restorable viewport state for full-transcript presentation.
    pub full_transcript_viewport: FullTranscriptViewportSnapshot,
    /// Tail-relative viewport requested by an embedding presentation.
    pub tail_viewport_request: Option<TailViewportPolicy>,
    /// Most recent resolution of the tail-relative request.
    pub tail_viewport_resolution: Option<TailOffsetResolution>,
    /// Tool lifecycle records retained until their event batch is finalized.
    pub lifecycle_state: ToolActivityState,
    /// Worker status that takes precedence over focused tool activity.
    pub worker_status: WorkerStatusState,
    /// Whether synchronized updates are enabled.
    pub sync_updates_enabled: bool,
    /// Whether history reset uses RIS.
    pub history_reset_uses_ris: bool,
    #[doc(hidden)]
    pub full_transcript_content_revision: u64,
    #[doc(hidden)]
    pub full_transcript_review_revision: u64,
    #[doc(hidden)]
    pub full_transcript_open_content_revision: Option<u64>,
    #[doc(hidden)]
    pub full_transcript_open_cols: u16,
    #[doc(hidden)]
    pub full_transcript_open_rows: u16,
    #[doc(hidden)]
    pub full_transcript_primary_recovery_entry_id: Option<u32>,
    #[doc(hidden)]
    pub compact_transcript_source_cache: CompactTranscriptSourceCache,
    #[doc(hidden)]
    pub full_transcript_projection_cache: FullTranscriptProjectionCache,
    /// Whether committed publication projection must be rebuilt before paint.
    pub publication_projection_invalid: bool,
}

impl Default for TranscriptRuntime {
    fn default() -> Self {
        let layout = Layout::from_size(24, 80, 4).expect("the default transcript layout is large enough");
        let mut store = TranscriptStore::default();
        store.command.next_entry_id = 1;
        store.command.command_output_render.styles = default_transcript_styles();
        let viewport = ViewportRuntimeState::new(layout);
        Self {
            layout,
            store,
            viewport,
            committed_frame_layout: CommittedLayoutSnapshot::default(),
            transcript_commit_state: TranscriptCommitState::Invalid,
            committed_retention_identity: RetentionIdentity::default(),
            has_committed_frame: false,
            terminal_reset_pending: false,
            terminal_dimensions_invalid: false,
            pending_resize_observation: None,
            resize_history_row_delta: None,
            resize_bottom_anchor_pending: false,
            render_requests: RenderRequestState::default(),
            frame_invalidations: FrameInvalidationSet::default(),
            transcript_band_dirty: false,
            has_painted_transcript: false,
            painting: false,
            shimmer_active: false,
            shimmer_is_overlay: false,
            paint_trace: transcript_painter::TranscriptPaintTrace::default(),
            transcript_release: TranscriptReleaseState::default(),
            transcript_depth: TranscriptDepth::Inline,
            full_transcript_viewport: FullTranscriptViewportSnapshot::default(),
            tail_viewport_request: None,
            tail_viewport_resolution: None,
            lifecycle_state: ToolActivityState::default(),
            worker_status: WorkerStatusState::default(),
            sync_updates_enabled: false,
            history_reset_uses_ris: false,
            full_transcript_content_revision: 0,
            full_transcript_review_revision: 0,
            full_transcript_open_content_revision: None,
            full_transcript_open_cols: 0,
            full_transcript_open_rows: 0,
            full_transcript_primary_recovery_entry_id: None,
            compact_transcript_source_cache: CompactTranscriptSourceCache::default(),
            full_transcript_projection_cache: FullTranscriptProjectionCache::default(),
            publication_projection_invalid: false,
        }
    }
}

#[allow(dead_code)]
struct OwnedRetentionEntryRows {
    entry_id: u32,
    removed_bytes: usize,
    before_rows: Vec<usize>,
    retained_rows: Vec<usize>,
    before_text: Vec<u8>,
    retained_text: Vec<u8>,
    assistant_before: Option<crate::assistant_wrap::RetentionSourceMap>,
    assistant_retained: Option<crate::assistant_wrap::RetentionSourceMap>,
}

fn rebase_retention_selection(mut selection: ViewportSelection, mapping: &RetentionRebase<'_>) -> ViewportSelection {
    let old = selection;
    selection.start_line = mapping.line(old.start_line);
    selection.line_count = mapping
        .line(old.start_line.saturating_add(old.line_count))
        .saturating_sub(selection.start_line);
    if old.split_active {
        selection.split_prefix_lines = mapping.line(old.split_prefix_lines);
        selection.split_suffix_start_line = mapping.line(old.split_suffix_start_line);
    }
    selection.partial_skip_rows = mapping
        .before_source()
        .transcript_visual_row_offsets
        .get(old.start_line)
        .zip(
            mapping
                .retained_source()
                .transcript_visual_row_offsets
                .get(selection.start_line),
        )
        .map_or(0, |(old_offset, new_offset)| {
            u16::try_from(
                mapping
                    .visual(old_offset.saturating_add(u32::from(old.partial_skip_rows)))
                    .saturating_sub(*new_offset),
            )
            .unwrap_or(u16::MAX)
        });
    selection
}

fn rebase_retention_history_origin(
    mut origin: Option<MeasuredHistoryOrigin>,
    mapping: &RetentionRebase<'_>,
) -> Option<MeasuredHistoryOrigin> {
    let value = origin.as_mut()?;
    if value.source_cols != mapping.before_source().columns {
        return None;
    }
    value.source_visual_offset = mapping.visual(value.source_visual_offset);
    if let Some(endpoint) = value.endpoint.as_mut() {
        endpoint.span_start_flow_offset = mapping.byte(endpoint.span_start_flow_offset);
        endpoint.flow_offset = mapping.byte(endpoint.flow_offset);
    }
    origin
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct LifecycleReduction {
    applied_activity_kind: Option<ToolActivityKind>,
    terminal_id: Option<ToolLifecycleId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ToolDetailSearch {
    index: usize,
    found: bool,
}

fn tool_detail_search(store: &TranscriptStore, entry_id: u32) -> ToolDetailSearch {
    match store
        .command
        .tool_details
        .binary_search_by_key(&entry_id, |detail| detail.entry_id)
    {
        Ok(index) => ToolDetailSearch { index, found: true },
        Err(index) => ToolDetailSearch { index, found: false },
    }
}

fn detail_index(store: &TranscriptStore, entry_id: u32) -> Result<usize, usize> {
    let search = tool_detail_search(store, entry_id);
    if search.found {
        Ok(search.index)
    } else {
        Err(search.index)
    }
}

fn upsert_lifecycle_detail_start(
    store: &mut TranscriptStore,
    entry_id: u32,
    lifecycle_id: &ToolLifecycleId,
    tool_name: &ToolName,
    activity_kind: ToolActivityKind,
    arguments_json: Option<&str>,
) {
    let captured_command = arguments_json
        .map(|arguments| is_captured_command_call(tool_name.as_str(), arguments))
        .or_else(|| (tool_name.as_str() == "run_command").then_some(true));
    match detail_index(store, entry_id) {
        Ok(index) => {
            let detail = &mut store.command.tool_details[index];
            detail.tool_name = tool_name.as_str().to_owned();
            if let Some(captured_command) = captured_command {
                detail.captured_command = captured_command;
            }
            detail.activity_kind = Some(activity_kind);
            if let Some(arguments) = arguments_json {
                detail.arguments_json = Some(arguments.to_owned());
            }
            detail.lifecycle_id = Some(lifecycle_id.clone());
        }
        Err(index) => {
            store.command.tool_details.insert(
                index,
                ToolDetailRecord {
                    entry_id,
                    created_at_ms: 0,
                    tool_name: tool_name.as_str().to_owned(),
                    captured_command: captured_command.unwrap_or(false),
                    activity_kind: Some(activity_kind),
                    arguments_json: arguments_json.map(str::to_owned),
                    result: None,
                    result_handle: None,
                    command_artifact_handle: None,
                    command_output_replay: None,
                    command_process_presentation: None,
                    command_display: None,
                    command_action_label: None,
                    outcome: None,
                    fallback_disposition: None,
                    lifecycle_id: Some(lifecycle_id.clone()),
                    presentation_group_id: None,
                    command_output_entry_id: None,
                },
            );
        }
    }
    store.mark_transcript_content_dirty();
}

fn commit_tool_presentation_group(
    store: &mut TranscriptStore,
    entry_id: u32,
    lifecycle_id: &ToolLifecycleId,
    presentation_group: Option<ToolPresentationGroupId>,
) {
    let Some(group) = presentation_group else {
        return;
    };
    if group.turn.get() == 0 || group.anchor_step.get() == 0 || group.turn != lifecycle_id.turn {
        return;
    }
    let Ok(index) = detail_index(store, entry_id) else {
        return;
    };
    if store.command.tool_details[index].presentation_group_id.is_none() {
        store.command.tool_details[index].presentation_group_id = Some(group);
        store.mark_transcript_content_dirty();
    }
}

fn command_output_entry_id_for_lifecycle(store: &TranscriptStore, lifecycle_id: &ToolLifecycleId) -> Option<u32> {
    store
        .command
        .command_output_blocks
        .iter()
        .find(|block| block.lifecycle_id.as_ref() == Some(lifecycle_id))
        .and_then(|block| {
            block
                .entry_id
                .or_else(|| block.live_entry_ids.first().copied())
                .or_else(|| block.source_entry_ids.first().copied())
                .or_else(|| block.lines.iter().find_map(|line| line.entry_id))
        })
}

fn append_command_process_entry(store: &mut TranscriptStore, lifecycle_id: &ToolLifecycleId) -> u32 {
    let entry_id = store.command.next_entry_id;
    store.command.next_entry_id = store.command.next_entry_id.wrapping_add(1);
    store.command.entries.push(TranscriptEntry::RawBytes {
        id: entry_id,
        created_at_ms: store.command.created_at_ms,
        inline_hidden: false,
        bytes: Vec::new(),
        class: RawEntryClass::CommandOutput,
        lifecycle_pinned: false,
    });
    let mut block = command_output_runtime::CommandOutputBlock::default();
    block.entry_id = Some(entry_id);
    block.lifecycle_id = Some(lifecycle_id.clone());
    block.lines.push(command_output_runtime::CommandOutputLine {
        entry_id: Some(entry_id),
        visible: false,
        ..command_output_runtime::CommandOutputLine::default()
    });
    block.source_entry_ids.push(entry_id);
    store.command.command_output_blocks.push(block);
    store.mark_transcript_content_dirty();
    entry_id
}

fn commit_lifecycle_terminal_detail(
    store: &mut TranscriptStore,
    record: &ToolPresentationRecord,
    terminal: &FinishedTool,
) {
    let tool_name = record
        .tool_name
        .clone()
        .unwrap_or_else(|| ToolName::new("tool").expect("fallback tool name is valid"));
    if detail_index(store, record.entry.get()).is_err() {
        upsert_lifecycle_detail_start(
            store,
            record.entry.get(),
            &record.id,
            &tool_name,
            record.activity_kind,
            None,
        );
    }
    let command_output_entry_id = if record.activity_kind == ToolActivityKind::Command {
        command_output_entry_id_for_lifecycle(store, &record.id).or_else(|| {
            terminal
                .result_memory
                .as_ref()
                .and_then(|memory| memory.command_process())
                .map(|_| append_command_process_entry(store, &record.id))
        })
    } else {
        None
    };
    let index = detail_index(store, record.entry.get()).expect("terminal detail was inserted before update");
    let detail = &mut store.command.tool_details[index];
    detail.activity_kind = Some(record.activity_kind);
    detail.outcome = Some(terminal.outcome.kind);
    detail.fallback_disposition = None;
    if let Some(result) = &terminal.result {
        detail.result = Some(result.clone());
    }
    if let Some(memory) = &terminal.result_memory {
        if let StoredOutput::OutOfLine { handle, .. } = memory.output() {
            detail.result_handle = Some(handle.clone());
        }
        if let Some(replay) = memory.command_output_replay() {
            detail.command_output_replay = Some(replay.clone());
        }
        detail.command_process_presentation = memory.command_process();
    } else {
        detail.command_process_presentation = None;
    }
    if let Some(handle) = &terminal.command_artifact_handle {
        detail.command_artifact_handle = Some(handle.clone());
    }
    if record.activity_kind == ToolActivityKind::Command {
        detail.command_output_entry_id = command_output_entry_id;
    }
    store.mark_transcript_content_dirty();
}

fn replace_lifecycle_status(
    store: &mut TranscriptStore,
    entry_id: u32,
    line: &[u8],
    place_at_end: bool,
) -> Result<(), TranscriptRuntimeError> {
    let replaced = if place_at_end {
        store.replace_pinned_tool_status_at_end_atomic(entry_id, line)?
    } else {
        store.replace_pinned_tool_status_atomic(entry_id, line)?
    };
    if replaced {
        Ok(())
    } else {
        Err(TranscriptStoreError::MissingLifecycleTranscriptEntry.into())
    }
}

fn lifecycle_event_turn_id(event: &ToolLifecycleEvent) -> TurnId {
    match event {
        ToolLifecycleEvent::Provisional(payload) => payload.id.turn,
        ToolLifecycleEvent::AuthoritativeStarted(payload) => payload.id.turn,
        ToolLifecycleEvent::Progress { id, .. } => id.turn,
        ToolLifecycleEvent::Terminal(payload) => payload.id.turn,
        ToolLifecycleEvent::TurnFinished(payload) => payload.turn,
    }
}

fn admit_lifecycle_start(state: &ToolActivityState, id: &ToolLifecycleId) -> bool {
    match state.admit_start(id) {
        StartAdmission::Accepted => true,
        StartAdmission::InvalidIdentity | StartAdmission::Finalized { .. } => false,
    }
}

fn create_tool_activity(
    store: &mut TranscriptStore,
    state: &mut ToolActivityState,
    id: ToolLifecycleId,
    tool_name: Option<ToolName>,
    activity_kind: ToolActivityKind,
    phase: ToolLifecyclePhase,
) -> u32 {
    let line = lifecycle_start_line(tool_name.as_ref().map(ToolName::as_str));
    let entry_id = store.append_pinned_tool_status_atomic(&line);
    let inserted = state.insert_record(id, tool_name, activity_kind, EntryId::new(entry_id), phase);
    debug_assert!(inserted);
    entry_id
}

fn apply_provisional_lifecycle(
    store: &mut TranscriptStore,
    state: &mut ToolActivityState,
    provisional: ProvisionalTool,
) -> Result<LifecycleReduction, TranscriptRuntimeError> {
    if !admit_lifecycle_start(state, &provisional.id) {
        return Ok(LifecycleReduction::default());
    }
    if let Some(record) = state.record(&provisional.id).cloned() {
        if record.phase == ToolLifecyclePhase::Terminal {
            return Ok(LifecycleReduction::default());
        }
        let Some(tool_name) = provisional.tool_name else {
            return Ok(LifecycleReduction::default());
        };
        upsert_lifecycle_detail_start(
            store,
            record.entry.get(),
            &provisional.id,
            &tool_name,
            provisional.activity_kind,
            None,
        );
        replace_lifecycle_status(
            store,
            record.entry.get(),
            &lifecycle_start_line(Some(tool_name.as_str())),
            false,
        )?;
        if let Some(current) = state.record_mut(&provisional.id) {
            current.tool_name = Some(tool_name);
            current.activity_kind = provisional.activity_kind;
        }
        commit_tool_presentation_group(
            store,
            record.entry.get(),
            &provisional.id,
            provisional.presentation_group,
        );
        return Ok(LifecycleReduction::default());
    }
    let fallback_name = ToolName::new("tool").expect("fallback tool name is valid");
    let detail_name = provisional.tool_name.clone().unwrap_or_else(|| fallback_name.clone());
    let entry_id = create_tool_activity(
        store,
        state,
        provisional.id.clone(),
        provisional.tool_name,
        provisional.activity_kind,
        ToolLifecyclePhase::Provisional,
    );
    upsert_lifecycle_detail_start(
        store,
        entry_id,
        &provisional.id,
        &detail_name,
        provisional.activity_kind,
        None,
    );
    commit_tool_presentation_group(store, entry_id, &provisional.id, provisional.presentation_group);
    Ok(LifecycleReduction::default())
}

fn apply_authoritative_lifecycle(
    store: &mut TranscriptStore,
    state: &mut ToolActivityState,
    started: StartedTool,
) -> Result<LifecycleReduction, TranscriptRuntimeError> {
    if !admit_lifecycle_start(state, &started.id) {
        return Ok(LifecycleReduction::default());
    }
    let alias_id = started
        .reconciles
        .as_ref()
        .map(|call| ToolLifecycleId::new(started.id.turn, call.clone()));
    let alias_is_distinct = alias_id.as_ref().is_some_and(|alias| alias != &started.id);
    if alias_is_distinct {
        let alias = alias_id.as_ref().expect("a distinct alias exists");
        if let Some(alias_record) = state.record(alias).cloned() {
            if state.record(&started.id).is_some() {
                return Err(TranscriptRuntimeError::LifecycleReconciliationCollision);
            }
            if alias_record.phase == ToolLifecyclePhase::Terminal {
                return Ok(LifecycleReduction::default());
            }
            upsert_lifecycle_detail_start(
                store,
                alias_record.entry.get(),
                &started.id,
                &started.tool_name,
                started.activity_kind,
                started.arguments_json.as_deref(),
            );
            replace_lifecycle_status(
                store,
                alias_record.entry.get(),
                &lifecycle_start_line(Some(started.tool_name.as_str())),
                started.place_after_current_transcript,
            )?;
            let rekeyed = state.rekey(
                alias,
                started.id.clone(),
                started.tool_name.clone(),
                started.activity_kind,
            );
            debug_assert!(rekeyed);
            if let Some(record) = state.record_mut(&started.id) {
                record.captured_command = detail_index(store, alias_record.entry.get())
                    .ok()
                    .is_some_and(|index| store.command.tool_details[index].captured_command);
            }
            commit_tool_presentation_group(store, alias_record.entry.get(), &started.id, started.presentation_group);
            return Ok(LifecycleReduction {
                applied_activity_kind: Some(started.activity_kind),
                terminal_id: None,
            });
        }
    }
    if let Some(record) = state.record(&started.id).cloned() {
        if record.phase == ToolLifecyclePhase::Terminal {
            return Ok(LifecycleReduction::default());
        }
        upsert_lifecycle_detail_start(
            store,
            record.entry.get(),
            &started.id,
            &started.tool_name,
            started.activity_kind,
            started.arguments_json.as_deref(),
        );
        replace_lifecycle_status(
            store,
            record.entry.get(),
            &lifecycle_start_line(Some(started.tool_name.as_str())),
            started.place_after_current_transcript,
        )?;
        let first_authoritative = state
            .promote(&started.id, started.tool_name.clone(), started.activity_kind)
            .expect("the lifecycle record was read before promotion");
        if let Some(current) = state.record_mut(&started.id) {
            current.captured_command = detail_index(store, record.entry.get())
                .ok()
                .is_some_and(|index| store.command.tool_details[index].captured_command);
        }
        commit_tool_presentation_group(store, record.entry.get(), &started.id, started.presentation_group);
        return Ok(LifecycleReduction {
            applied_activity_kind: first_authoritative.then_some(started.activity_kind),
            terminal_id: None,
        });
    }
    let entry_id = create_tool_activity(
        store,
        state,
        started.id.clone(),
        Some(started.tool_name.clone()),
        started.activity_kind,
        ToolLifecyclePhase::Authoritative,
    );
    upsert_lifecycle_detail_start(
        store,
        entry_id,
        &started.id,
        &started.tool_name,
        started.activity_kind,
        started.arguments_json.as_deref(),
    );
    if let Some(record) = state.record_mut(&started.id) {
        record.captured_command = detail_index(store, entry_id)
            .ok()
            .is_some_and(|index| store.command.tool_details[index].captured_command);
    }
    commit_tool_presentation_group(store, entry_id, &started.id, started.presentation_group);
    Ok(LifecycleReduction {
        applied_activity_kind: Some(started.activity_kind),
        terminal_id: None,
    })
}

fn apply_progress_lifecycle(
    store: &mut TranscriptStore,
    state: &ToolActivityState,
    id: ToolLifecycleId,
    text: String,
) -> Result<LifecycleReduction, TranscriptRuntimeError> {
    let Some(record) = state.record(&id) else {
        return if state.is_fenced(id.turn) {
            Ok(LifecycleReduction::default())
        } else {
            Err(TranscriptRuntimeError::UnknownToolLifecycleIdentity)
        };
    };
    if record.phase != ToolLifecyclePhase::Terminal {
        replace_lifecycle_status(store, record.entry.get(), &lifecycle_line(&text), false)?;
    }
    Ok(LifecycleReduction::default())
}

fn apply_terminal_lifecycle(
    store: &mut TranscriptStore,
    state: &mut ToolActivityState,
    terminal: FinishedTool,
) -> Result<LifecycleReduction, TranscriptRuntimeError> {
    let Some(record) = state.record(&terminal.id).cloned() else {
        return if state.is_fenced(terminal.id.turn) {
            Ok(LifecycleReduction::default())
        } else {
            Err(TranscriptRuntimeError::UnknownToolLifecycleIdentity)
        };
    };
    replace_lifecycle_status(
        store,
        record.entry.get(),
        &lifecycle_terminal_line(
            store.command.command_output_render.styles,
            terminal.outcome.kind,
            terminal.outcome.summary.as_bytes(),
        ),
        false,
    )?;
    commit_lifecycle_terminal_detail(store, &record, &terminal);
    if let Some(current) = state.record_mut(&terminal.id) {
        current.phase = ToolLifecyclePhase::Terminal;
    }
    Ok(LifecycleReduction {
        applied_activity_kind: None,
        terminal_id: Some(terminal.id),
    })
}

fn apply_turn_finished_lifecycle(
    store: &mut TranscriptStore,
    state: &mut ToolActivityState,
    finished: TurnFinished,
    preserve_normal_buffer_anchor: bool,
) -> Result<LifecycleReduction, TranscriptRuntimeError> {
    if finished.turn.get() == 0 {
        return Err(TranscriptRuntimeError::InvalidTurnId);
    }
    if !state.should_apply_turn_finished(finished.turn) {
        return Ok(LifecycleReduction::default());
    }
    let fallbacks = state.fallback_records(finished.turn);
    let styles = store.command.command_output_render.styles;
    let updates = fallbacks
        .iter()
        .map(|fallback| transcript_store::LifecycleEntryUpdate {
            entry_id: fallback.entry.get(),
            bytes: lifecycle_fallback_line(styles, finished.outcome, fallback.was_provisional),
        })
        .collect::<Vec<_>>();
    let missing_detail_count = fallbacks
        .iter()
        .filter(|fallback| detail_index(store, fallback.entry.get()).is_err())
        .count();
    if preserve_normal_buffer_anchor {
        store.replace_pinned_tool_statuses_preserving_normal_buffer_anchor_atomic(&updates, missing_detail_count)?;
    } else {
        store.replace_pinned_tool_statuses_atomic(&updates, missing_detail_count)?;
    }
    for fallback in &fallbacks {
        let record = state
            .record(&fallback.id)
            .cloned()
            .expect("fallback records come from lifecycle state");
        let tool_name = record
            .tool_name
            .clone()
            .unwrap_or_else(|| ToolName::new("tool").expect("fallback tool name is valid"));
        if detail_index(store, fallback.entry.get()).is_err() {
            upsert_lifecycle_detail_start(
                store,
                fallback.entry.get(),
                &fallback.id,
                &tool_name,
                record.activity_kind,
                None,
            );
        }
        let index = detail_index(store, fallback.entry.get()).expect("fallback detail was inserted before update");
        let detail = &mut store.command.tool_details[index];
        detail.outcome = match finished.outcome {
            TurnPresentationOutcome::Completed => Some(ToolOutcomeKind::Completed),
            TurnPresentationOutcome::Interrupted => Some(ToolOutcomeKind::Cancelled),
            TurnPresentationOutcome::Failed => Some(ToolOutcomeKind::Failed),
            TurnPresentationOutcome::Paused => None,
        };
        detail.fallback_disposition = lifecycle_fallback_disposition(finished.outcome, fallback.was_provisional);
    }
    store.mark_transcript_content_dirty();
    if finished.outcome == TurnPresentationOutcome::Paused {
        let entry_ids = state
            .paused_turn_entries(finished.turn)
            .into_iter()
            .map(EntryId::get)
            .collect::<Vec<_>>();
        store.clear_lifecycle_pins_atomic(&entry_ids)?;
        state.release_paused_turn(finished.turn);
    } else {
        state.commit_turn_finished(finished.turn, &fallbacks);
    }
    Ok(LifecycleReduction::default())
}

fn reduce_tool_lifecycle(
    store: &mut TranscriptStore,
    state: &mut ToolActivityState,
    event: ToolLifecycleEvent,
    preserve_normal_buffer_anchor: bool,
) -> Result<LifecycleReduction, TranscriptRuntimeError> {
    match event {
        ToolLifecycleEvent::Provisional(provisional) => apply_provisional_lifecycle(store, state, provisional),
        ToolLifecycleEvent::AuthoritativeStarted(started) => apply_authoritative_lifecycle(store, state, started),
        ToolLifecycleEvent::Progress { id, text } => apply_progress_lifecycle(store, state, id, text),
        ToolLifecycleEvent::Terminal(terminal) => apply_terminal_lifecycle(store, state, terminal),
        ToolLifecycleEvent::TurnFinished(finished) => {
            apply_turn_finished_lifecycle(store, state, finished, preserve_normal_buffer_anchor)
        }
    }
}

fn historical_tool_detail_start(
    store: &mut TranscriptStore,
    entry_id: u32,
    lifecycle_id: Option<&ToolLifecycleId>,
    call: &ToolCall,
    activity_kind: Option<ToolActivityKind>,
) {
    let captured_command = is_captured_command_call(call.name.as_str(), &call.arguments_json);
    let search = tool_detail_search(store, entry_id);
    if search.found {
        let detail = &mut store.command.tool_details[search.index];
        detail.tool_name = call.name.as_str().to_owned();
        detail.captured_command = captured_command;
        if let Some(activity_kind) = activity_kind {
            detail.activity_kind = Some(activity_kind);
        }
        detail.arguments_json = Some(call.arguments_json.clone());
        if let Some(lifecycle_id) = lifecycle_id {
            detail.lifecycle_id = Some(lifecycle_id.clone());
        }
        return;
    }
    store.command.tool_details.insert(
        search.index,
        ToolDetailRecord {
            entry_id,
            created_at_ms: 0,
            tool_name: call.name.as_str().to_owned(),
            captured_command,
            activity_kind,
            arguments_json: Some(call.arguments_json.clone()),
            result: None,
            result_handle: None,
            command_artifact_handle: None,
            command_output_replay: None,
            command_process_presentation: None,
            command_display: None,
            command_action_label: None,
            outcome: None,
            fallback_disposition: None,
            lifecycle_id: lifecycle_id.cloned(),
            presentation_group_id: None,
            command_output_entry_id: None,
        },
    );
}

fn latest_command_output_entry_id(store: &TranscriptStore) -> Option<u32> {
    store
        .command
        .command_output_blocks
        .iter()
        .rev()
        .find_map(|block| block.entry_id)
}

fn retained_command_output_entry_id_for_lifecycle(
    store: &TranscriptStore,
    lifecycle_id: Option<&ToolLifecycleId>,
) -> Option<u32> {
    let lifecycle_id = lifecycle_id?;
    let block = store
        .command
        .command_output_blocks
        .iter()
        .find(|block| block.lifecycle_id.as_ref() == Some(lifecycle_id))?;
    block
        .entry_id
        .or_else(|| block.live_entry_ids.first().copied())
        .or_else(|| block.source_entry_ids.first().copied())
        .or_else(|| block.lines.iter().find_map(|line| line.entry_id))
}

fn prepare_command_process_presentation_entry(
    store: &mut TranscriptStore,
    lifecycle_id: Option<&ToolLifecycleId>,
) -> u32 {
    let entry_id =
        store.append_raw_bytes_entry_classified_at(b"", RawEntryClass::CommandOutput, store.command.created_at_ms);
    let mut block = command_output_runtime::CommandOutputBlock::default();
    block.entry_id = Some(entry_id);
    block.lifecycle_id = lifecycle_id.cloned();
    block.lines.push(command_output_runtime::CommandOutputLine {
        stream: Stream::Stdout,
        text: Vec::new(),
        entry_id: Some(entry_id),
        visible: false,
        ..command_output_runtime::CommandOutputLine::default()
    });
    block.source_entry_ids.push(entry_id);
    store.command.command_output_blocks.push(block);
    entry_id
}

#[allow(clippy::too_many_arguments)]
fn historical_tool_detail_terminal(
    store: &mut TranscriptStore,
    entry_id: u32,
    lifecycle_id: Option<&ToolLifecycleId>,
    activity_kind: ToolActivityKind,
    outcome: ToolOutcomeKind,
    result: Option<String>,
    result_handle: Option<String>,
    command_artifact_handle: Option<String>,
    command_output_replay: Option<trogonai_harness_types::CommandOutputReplay>,
    command_process_presentation: Option<CommandProcessOutcome>,
    command_output_entry_id_override: Option<u32>,
) {
    let mut command_output_entry_id = if activity_kind == ToolActivityKind::Command {
        command_output_entry_id_override.or_else(|| retained_command_output_entry_id_for_lifecycle(store, lifecycle_id))
    } else {
        None
    };
    if activity_kind == ToolActivityKind::Command
        && command_process_presentation.is_some()
        && command_output_entry_id.is_none()
    {
        command_output_entry_id = Some(prepare_command_process_presentation_entry(store, lifecycle_id));
    }
    let index = detail_index(store, entry_id).expect("historical detail start precedes terminal");
    let detail = &mut store.command.tool_details[index];
    detail.activity_kind = Some(activity_kind);
    detail.outcome = Some(outcome);
    detail.fallback_disposition = None;
    if let Some(result) = result {
        detail.result = Some(result);
    }
    if let Some(result_handle) = result_handle {
        detail.result_handle = Some(result_handle);
    }
    if let Some(command_artifact_handle) = command_artifact_handle {
        detail.command_artifact_handle = Some(command_artifact_handle);
    }
    if let Some(command_output_replay) = command_output_replay {
        detail.command_output_replay = Some(command_output_replay);
    }
    detail.command_process_presentation = command_process_presentation;
    if activity_kind == ToolActivityKind::Command {
        detail.command_output_entry_id = command_output_entry_id;
    }
}

fn attach_historical_tool_detail_resolved(
    store: &mut TranscriptStore,
    entry_id: u32,
    call: &ToolCall,
    activity_kind: ToolActivityKind,
    result: &PersistedToolResult,
    lifecycle_id: Option<&ToolLifecycleId>,
    command_output_entry_id: Option<u32>,
) {
    let context_deferred = result.is_context_deferred();
    let deferred = result.is_deferred();
    let command_artifact_handle = if !deferred && activity_kind == ToolActivityKind::Command {
        command_output_runtime::command_artifact_handle_from_result(&result.output).map(str::to_owned)
    } else {
        None
    };
    historical_tool_detail_start(store, entry_id, lifecycle_id, call, Some(activity_kind));
    let outcome = if context_deferred {
        ToolOutcomeKind::Deferred
    } else if deferred {
        ToolOutcomeKind::Denied
    } else if result.status == PersistedToolStatus::Success
        || (activity_kind == ToolActivityKind::Command && result.memory.command_process().is_some())
    {
        ToolOutcomeKind::Completed
    } else {
        ToolOutcomeKind::Failed
    };
    let result_text = (!deferred).then(|| result.output.clone());
    let result_handle = if deferred {
        None
    } else {
        match result.memory.output() {
            StoredOutput::OutOfLine { handle, .. } => Some(handle.clone()),
            StoredOutput::Inline => None,
        }
    };
    let command_output_replay = (!deferred)
        .then(|| result.memory.command_output_replay().cloned())
        .flatten();
    let command_process_presentation = (!deferred).then(|| result.memory.command_process()).flatten();
    historical_tool_detail_terminal(
        store,
        entry_id,
        lifecycle_id,
        activity_kind,
        outcome,
        result_text,
        result_handle,
        command_artifact_handle,
        command_output_replay,
        command_process_presentation,
        command_output_entry_id,
    );
}

impl TranscriptRuntime {
    /// Removes retained transcript content without reusing entry identities.
    pub fn clear_transcript(&mut self) {
        self.store.clear_transcript();
        self.lifecycle_state = ToolActivityState::default();
        self.compact_transcript_source_cache.clear();
        self.mark_transcript_structure_dirty("clear transcript");
    }

    /// Captures the newest complete rows from the visible transcript band.
    ///
    /// The terminal shadow is supplied explicitly because detached transcript
    /// runtimes share their owning surface's physical grid.
    #[must_use]
    pub fn snapshot_visible_transcript_text(
        &self,
        shadow_vt: Option<&Grid>,
        max_bytes: usize,
    ) -> Option<VisibleTranscriptSnapshot> {
        let grid = shadow_vt?;
        let first_row = self.viewport.last_visible_transcript_top_row;
        let last_row = self.viewport.last_visible_transcript_last_row;
        if !self.has_painted_transcript || first_row == 0 || last_row < first_row {
            return None;
        }

        let footer_gap_rows = if !self.committed_frame_layout.footer_area.is_empty()
            && self.committed_frame_layout.footer_area.top > last_row
        {
            self.committed_frame_layout.footer_area.top - last_row - 1
        } else {
            0
        };
        let footer_gap_bytes = usize::from(footer_gap_rows);
        if footer_gap_bytes >= max_bytes {
            return None;
        }
        let text_byte_limit = max_bytes - footer_gap_bytes;
        let mut start_row = first_row;
        let leading_welcome_visible = matches!(
            self.entries().first(),
            Some(TranscriptEntry::RawBytes {
                inline_hidden: false,
                class: RawEntryClass::Welcome,
                ..
            })
        ) && self.viewport.last_viewport_selection.is_some_and(|selection| {
            selection.start_line == 0 || (selection.split_active && selection.split_prefix_lines > 0)
        });
        if leading_welcome_visible {
            let mut saw_welcome_text = false;
            while start_row <= last_row {
                let mut line = String::new();
                grid.row_text_trimmed(start_row, &mut line);
                if line.is_empty() {
                    if saw_welcome_text {
                        start_row = start_row.saturating_add(1);
                        break;
                    }
                } else {
                    saw_welcome_text = true;
                }
                if start_row == last_row {
                    break;
                }
                start_row += 1;
            }
            if !saw_welcome_text || start_row > last_row {
                return None;
            }
        }

        let mut selected_start = None;
        let mut selected_bytes = 0;
        let mut row = last_row;
        loop {
            let mut line = String::new();
            grid.row_styled_text_trimmed(row, &mut line);
            if line.len() >= text_byte_limit - selected_bytes {
                break;
            }
            selected_bytes += line.len() + 1;
            selected_start = Some(row);
            if row == start_row {
                break;
            }
            row -= 1;
        }

        let selected_start = selected_start?;
        let mut text = Vec::with_capacity(selected_bytes + footer_gap_bytes);
        let mut has_content = false;
        row = selected_start;
        loop {
            let mut line = String::new();
            grid.row_styled_text_trimmed(row, &mut line);
            has_content |= !line.is_empty();
            text.extend_from_slice(line.as_bytes());
            text.push(b'\n');
            if row == last_row {
                break;
            }
            row += 1;
        }
        if !has_content {
            return None;
        }
        text.extend(std::iter::repeat_n(b'\n', footer_gap_bytes));
        Some(VisibleTranscriptSnapshot {
            text,
            terminal_rows: grid.rows(),
            terminal_cols: grid.cols(),
            complete: selected_start == start_row,
        })
    }

    /// Starts a new visual epoch while retaining live tool identities.
    pub fn reset_visual_epoch(&mut self, welcome: &[u8]) {
        self.store.reset_visual_epoch(welcome);
        self.close_full_transcript_state();
        self.compact_transcript_source_cache.clear();
        self.viewport.pending_scroll_compact = false;
        self.has_painted_transcript = false;
        self.viewport.last_visible_transcript_top_row = self.viewport.owned_top_row;
        self.viewport.last_visible_transcript_start_line = 0;
        self.viewport.last_visible_transcript_partial_skip_rows = 0;
        self.viewport.last_visible_transcript_split_active = false;
        self.viewport.last_visible_transcript_split_prefix_lines = 0;
        self.viewport.last_visible_transcript_split_suffix_start_line = 0;
        self.viewport.last_viewport_selection = None;
        self.mark_transcript_structure_dirty("visual epoch reset");
    }

    /// Applies one tool lifecycle event as an atomic retained-state mutation.
    ///
    /// The detached store and lifecycle copies are committed together only
    /// after every identity, transcript, detail, and command-output update
    /// succeeds.
    pub fn apply_tool_lifecycle(
        &mut self,
        event: ToolLifecycleEvent,
    ) -> Result<LifecycleTransition, TranscriptRuntimeError> {
        self.apply_tool_lifecycle_with_anchor_policy(event, false)
    }

    /// Applies one lifecycle event while preserving a compatible normal-buffer anchor.
    pub fn apply_tool_lifecycle_preserving_normal_buffer_anchor(
        &mut self,
        event: ToolLifecycleEvent,
    ) -> Result<LifecycleTransition, TranscriptRuntimeError> {
        self.apply_tool_lifecycle_with_anchor_policy(event, true)
    }

    fn apply_tool_lifecycle_with_anchor_policy(
        &mut self,
        event: ToolLifecycleEvent,
        preserve_normal_buffer_anchor: bool,
    ) -> Result<LifecycleTransition, TranscriptRuntimeError> {
        let _event_turn_id = lifecycle_event_turn_id(&event);
        let previous_focused_entry = self.lifecycle_state.focused_record().map(|record| record.entry);
        let mut store = self.store.clone();
        store.reconciliation = None;
        let mut lifecycle_state = self.lifecycle_state.clone();
        let reduction = reduce_tool_lifecycle(&mut store, &mut lifecycle_state, event, preserve_normal_buffer_anchor)?;
        let terminal_record = reduction
            .terminal_id
            .as_ref()
            .and_then(|id| lifecycle_state.record(id))
            .cloned();
        self.store = store;
        self.lifecycle_state = lifecycle_state;
        if let Some((mode, reason)) = self.store.reconciliation.take() {
            let rendered_flow = self.prepare_transcript_source(None).bytes;
            self.reconcile_transcript_commit_source_with_rewrite_mode(&rendered_flow, false, reason, mode);
        }
        self.mark_transcript_content_dirty();
        Ok(LifecycleTransition {
            previous_focused_entry,
            snapshot: self.lifecycle_snapshot(),
            applied_activity_kind: reduction.applied_activity_kind,
            terminal_record,
        })
    }

    /// Releases lifecycle pins and records the batch's finalized turn.
    ///
    /// Cleanup is committed only after every pin has been validated and
    /// released, so a missing or already-released pin leaves both stores
    /// unchanged.
    pub fn finish_lifecycle_batch(&mut self) -> Result<(), TranscriptRuntimeError> {
        let Some(watermark) = self.lifecycle_state.batch_finalized_turn_watermark() else {
            return Ok(());
        };
        let previous_entry_ids = self.retained_entry_ids();
        let entry_ids = self
            .lifecycle_state
            .cleanup_entries(watermark)
            .into_iter()
            .map(EntryId::get)
            .collect::<Vec<_>>();
        let mut store = self.store.clone();
        store.clear_lifecycle_pins_atomic(&entry_ids)?;
        let mut lifecycle_state = self.lifecycle_state.clone();
        lifecycle_state.commit_cleanup(watermark);
        self.store = store;
        self.lifecycle_state = lifecycle_state;
        self.reconcile_after_retained_mutation(&previous_entry_ids, "lifecycle pin cleanup retention");
        self.mark_transcript_content_dirty();
        Ok(())
    }

    /// Immutable lifecycle state for frame and worker orchestration.
    #[must_use]
    pub fn lifecycle_snapshot(&self) -> LifecycleSnapshot {
        LifecycleSnapshot {
            finalized_turn_watermark: self.lifecycle_state.finalized_turn_watermark(),
            active_tool_count: self.lifecycle_state.active_count(),
            focused_entry: self.lifecycle_state.focused_record().map(|record| record.entry),
            focused_activity_kind: self.lifecycle_state.focused_record().map(|record| record.activity_kind),
            activity: self.activity_projection(),
        }
    }

    /// Activity row derived from the most recently focused live tool.
    #[must_use]
    pub fn activity_projection(&self) -> ActivityProjection {
        if let Some(projection) = self.worker_status.projection() {
            return projection;
        }
        let Some(record) = self.lifecycle_state.focused_record() else {
            return ActivityProjection::None;
        };
        let Some(label) = self.store.tool_status_entry_label(record.entry.get()) else {
            return ActivityProjection::None;
        };
        ActivityProjection::ToolSlot {
            entry: record.entry,
            fallback_label: String::from_utf8_lossy(label).into_owned(),
            active: record.phase != ToolLifecyclePhase::Terminal,
            kind: record.activity_kind,
            thinking_label: None,
        }
    }

    /// Mutable worker-status state used by frame orchestration.
    pub const fn worker_status_state(&mut self) -> &mut WorkerStatusState {
        &mut self.worker_status
    }

    /// Entry id of the most recently focused lifecycle record.
    #[must_use]
    pub fn focused_tool_entry_id(&self) -> Option<u32> {
        self.lifecycle_state.focused_record().map(|record| record.entry.get())
    }

    /// Activity kind of the most recently focused lifecycle record.
    #[must_use]
    pub fn focused_tool_activity_kind(&self) -> Option<ToolActivityKind> {
        self.lifecycle_state.focused_record().map(|record| record.activity_kind)
    }

    /// Lifecycle record for one tool call.
    #[must_use]
    pub fn tool_activity_record(&self, id: &ToolLifecycleId) -> Option<&ToolPresentationRecord> {
        self.lifecycle_state.record(id)
    }

    /// Number of tool calls still represented by lifecycle state.
    #[must_use]
    pub fn tool_activity_record_count(&self) -> usize {
        self.lifecycle_state.record_count()
    }

    /// Number of tool calls that have not reached a terminal event.
    #[must_use]
    pub fn active_tool_activity_count(&self) -> usize {
        self.lifecycle_state.active_count()
    }

    /// Publishes cancellation presentation for active tools without closing lifecycle state.
    pub fn present_active_tool_cancellation(&mut self) -> Result<bool, TranscriptRuntimeError> {
        self.assert_can_mutate_transcript()?;
        let Some(focused) = self.lifecycle_state.focused_record().cloned() else {
            return Ok(false);
        };
        let turn = focused.id.turn;
        let active = self.lifecycle_state.fallback_records(turn);
        if active.is_empty() {
            return Ok(false);
        }
        let styles = self.store.command.command_output_render.styles;
        let line = lifecycle_terminal_line(styles, ToolOutcomeKind::Cancelled, b"Cancelled");
        let missing_detail_count = active
            .iter()
            .filter(|entry| detail_index(&self.store, entry.entry.get()).is_err())
            .count();
        let updates = active
            .iter()
            .map(|entry| transcript_store::LifecycleEntryUpdate {
                entry_id: entry.entry.get(),
                bytes: line.clone(),
            })
            .collect::<Vec<_>>();
        self.store
            .replace_pinned_tool_statuses_atomic(&updates, missing_detail_count)?;
        self.lifecycle_state.mark_turn_cancellation_presented(turn);
        for entry in &active {
            let record = self
                .lifecycle_state
                .record(&entry.id)
                .cloned()
                .expect("fallback records come from lifecycle state");
            let tool_name = record
                .tool_name
                .clone()
                .unwrap_or_else(|| ToolName::new("tool").expect("fallback tool name is valid"));
            if detail_index(&self.store, entry.entry.get()).is_err() {
                upsert_lifecycle_detail_start(
                    &mut self.store,
                    entry.entry.get(),
                    &entry.id,
                    &tool_name,
                    record.activity_kind,
                    None,
                );
            }
            if let Some(record_mut) = self.lifecycle_state.record_mut(&entry.id) {
                record_mut.cancellation_presentation = CancellationPresentation::ToolStatus;
            }
            let index =
                detail_index(&self.store, entry.entry.get()).expect("fallback detail was inserted before update");
            let detail = &mut self.store.command.tool_details[index];
            detail.outcome = Some(ToolOutcomeKind::Cancelled);
            detail.fallback_disposition = None;
        }
        self.mark_transcript_content_dirty();
        Ok(true)
    }

    /// Returns whether a retained entry is protected by an active lifecycle.
    #[must_use]
    pub fn is_lifecycle_pinned(&self, entry_id: u32) -> bool {
        self.store.is_lifecycle_pinned(entry_id)
    }

    /// Number of retained entries protected by active lifecycles.
    #[must_use]
    pub fn lifecycle_pin_count(&self) -> usize {
        self.store.lifecycle_pin_count()
    }

    /// Returns retained tool detail for one transcript entry.
    ///
    /// Production reads retained detail through the projection builders; the
    /// tests use this to see what a mutation left behind.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn tool_detail_for_entry(&self, entry_id: u32) -> Option<&ToolDetailRecord> {
        let search = tool_detail_search(&self.store, entry_id);
        search.found.then(|| &self.store.command.tool_details[search.index])
    }

    /// Sets command metadata on the retained detail for one lifecycle identity.
    pub fn set_tool_command_metadata(
        &mut self,
        id: &ToolLifecycleId,
        display: &str,
        action_label: &str,
    ) -> Result<(), TranscriptRuntimeError> {
        let record = self
            .lifecycle_state
            .record(id)
            .ok_or(TranscriptRuntimeError::UnknownToolLifecycleIdentity)?;
        self.set_tool_command_metadata_for_entry(record.entry.get(), display, action_label)
    }

    /// Sets command metadata on one retained tool-detail row.
    pub fn set_tool_command_metadata_for_entry(
        &mut self,
        entry_id: u32,
        display: &str,
        action_label: &str,
    ) -> Result<(), TranscriptRuntimeError> {
        self.assert_can_mutate_transcript()?;
        let search = tool_detail_search(&self.store, entry_id);
        if !search.found {
            return Err(TranscriptRuntimeError::MissingToolDetail);
        }
        let detail = &mut self.store.command.tool_details[search.index];
        detail.command_display = Some(display.to_owned());
        detail.command_action_label = Some(action_label.to_owned());
        self.mark_transcript_content_dirty_from(entry_id);
        Ok(())
    }

    /// Attaches a completed historical tool call to one retained entry.
    pub fn attach_historical_tool_detail(
        &mut self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
    ) {
        attach_historical_tool_detail_resolved(&mut self.store, entry_id, call, activity_kind, result, None, None);
        self.mark_transcript_content_dirty_from(entry_id);
    }

    /// Attaches historical tool detail with an explicit lifecycle identity.
    pub fn attach_historical_tool_detail_with_lifecycle(
        &mut self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
        lifecycle_id: Option<&ToolLifecycleId>,
    ) {
        attach_historical_tool_detail_resolved(
            &mut self.store,
            entry_id,
            call,
            activity_kind,
            result,
            lifecycle_id,
            None,
        );
        self.mark_transcript_content_dirty_from(entry_id);
    }

    /// Attaches historical detail to the latest command-output entry and synchronizes it.
    pub fn attach_historical_tool_detail_after_command_output(
        &mut self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
    ) {
        self.attach_historical_tool_detail_after_command_output_detached(entry_id, call, activity_kind, result);
        if command_output_runtime::sync_command_output_block_entries(&mut self.store.command) {
            self.store.rebuild_transcript_cache_after_structured_rewrite();
            self.store.recompute_cursor_from_transcript();
            self.mark_transcript_content_dirty();
        }
    }

    /// Attaches historical detail after command output without rebuilding compact presentation.
    pub fn attach_historical_tool_detail_after_command_output_detached(
        &mut self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
    ) {
        let command_output_entry_id = latest_command_output_entry_id(&self.store);
        attach_historical_tool_detail_resolved(
            &mut self.store,
            entry_id,
            call,
            activity_kind,
            result,
            None,
            command_output_entry_id,
        );
        self.mark_transcript_content_dirty_from(entry_id);
    }

    /// Attaches a historical tool call whose terminal result was never recorded.
    pub fn attach_historical_tool_call_without_result(&mut self, entry_id: u32, call: &ToolCall) {
        historical_tool_detail_start(&mut self.store, entry_id, None, call, None);
        let index = detail_index(&self.store, entry_id).expect("historical detail was inserted");
        self.store.command.tool_details[index].outcome = Some(ToolOutcomeKind::Failed);
        self.mark_transcript_content_dirty_from(entry_id);
    }

    /// Associates historical command detail with the latest sealed command-output entry.
    pub fn attach_historical_command_output(&mut self, entry_id: u32) {
        let Some(command_output_entry_id) = latest_command_output_entry_id(&self.store) else {
            return;
        };
        let Ok(index) = detail_index(&self.store, entry_id) else {
            return;
        };
        self.store.command.tool_details[index].command_output_entry_id = Some(command_output_entry_id);
        self.mark_transcript_content_dirty_from(entry_id);
    }

    /// Attaches a historical command that ended through cancellation.
    pub fn attach_historical_cancelled_command_detail(
        &mut self,
        entry_id: u32,
        call: &ToolCall,
        command_artifact_handle: Option<&str>,
        replayed_output: bool,
    ) {
        historical_tool_detail_start(&mut self.store, entry_id, None, call, Some(ToolActivityKind::Command));
        let command_output_entry_id = replayed_output
            .then(|| latest_command_output_entry_id(&self.store))
            .flatten();
        historical_tool_detail_terminal(
            &mut self.store,
            entry_id,
            None,
            ToolActivityKind::Command,
            ToolOutcomeKind::Cancelled,
            None,
            None,
            command_artifact_handle.map(str::to_owned),
            None,
            None,
            command_output_entry_id,
        );
        self.mark_transcript_content_dirty_from(entry_id);
    }

    /// Returns whether any retained tool detail references stored output.
    #[must_use]
    pub fn has_stored_result_details(&self) -> bool {
        self.store.command.tool_details.iter().any(|detail| {
            detail.result_handle.is_some()
                || detail.command_artifact_handle.is_some()
                || detail.command_output_replay.is_some()
        })
    }

    /// Maps one command-output source entry back to its lifecycle-owned detail.
    #[must_use]
    pub fn detail_entry_id_for_command_output_source(&self, source_entry_id: u32) -> Option<u32> {
        let block = self.store.command.command_output_blocks.iter().find(|block| {
            block.entry_id == Some(source_entry_id)
                || block.source_entry_ids.contains(&source_entry_id)
                || block.live_entry_ids.contains(&source_entry_id)
        })?;
        let lifecycle_id = block.lifecycle_id.as_ref()?;
        self.store
            .command
            .tool_details
            .iter()
            .find(|detail| detail.lifecycle_id.as_ref() == Some(lifecycle_id))
            .map(|detail| detail.entry_id)
    }

    /// Removes detail whose owning transcript entries were not retained.
    pub fn prune_tool_details_for_retained_entries(&mut self, retained_entry_ids: &EntryIdSet) {
        self.store
            .command
            .tool_details
            .retain(|detail| retained_entry_ids.contains(&detail.entry_id));
    }

    /// Clears retained detail and both full-transcript caches, then closes review.
    pub fn clear_full_transcript_details(&mut self) {
        self.compact_transcript_source_cache.clear();
        self.full_transcript_projection_cache = FullTranscriptProjectionCache::default();
        self.store.command.tool_details.clear();
        self.store.command.full_detail_records.clear();
        self.close_full_transcript_state();
    }

    /// Appends one full-only detail record and marks full-transcript content dirty.
    pub fn append_full_detail_record(&mut self, notice: SemanticNotice, created_at_ms: i64) {
        self.store
            .command
            .full_detail_records
            .push(crate::command_output_runtime::FullDetailRecord { notice, created_at_ms });
        self.mark_transcript_content_dirty();
    }

    /// Retained semantic transcript entries.
    #[must_use]
    pub fn entries(&self) -> &[TranscriptEntry] {
        &self.store.command.entries
    }

    /// Returns provenance for rows in the committed transcript projection.
    #[must_use]
    pub fn committed_row_provenance(&self) -> &[RowProvenance] {
        match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => &[],
            TranscriptCommitState::Stable(anchor) => &anchor.row_provenance,
            TranscriptCommitState::Recovering(receipt) => &receipt.row_provenance,
        }
    }

    /// Starts a paint observation and returns the compact-cache byte length.
    ///
    /// # Panics
    ///
    /// Panics when another paint observation is already active.
    pub fn begin_paint(&mut self) -> usize {
        assert!(!self.painting, "paint observation is already active");
        self.painting = true;
        self.store.transcript.len()
    }

    /// Ends a paint observation.
    pub fn end_paint(&mut self, entry_len: usize) {
        self.painting = false;
        let _mutated_during_paint = self.store.transcript.len() != entry_len;
    }

    /// Starts a paint observation without retaining a cache-length guard.
    ///
    /// # Panics
    ///
    /// Panics when another paint observation is already active.
    pub fn begin_paint_silent(&mut self) {
        assert!(!self.painting, "paint observation is already active");
        self.painting = true;
    }

    /// Ends a silent paint observation.
    pub fn end_paint_silent(&mut self) {
        self.painting = false;
    }

    /// Rejects transcript mutation while a paint observation is active.
    ///
    /// # Errors
    ///
    /// Returns [`TranscriptRuntimeError::PaintGuardViolated`] during paint.
    pub fn assert_can_mutate_transcript(&self) -> Result<(), TranscriptRuntimeError> {
        if self.painting {
            return Err(TranscriptRuntimeError::PaintGuardViolated);
        }
        Ok(())
    }

    /// Initializes the compact transcript cache backing.
    pub fn init_backing(&mut self) {
        self.store.init_backing();
    }

    /// Ensures the compact transcript cache has its configured reservation.
    pub fn ensure_paint_reservation(&mut self) {
        self.store.ensure_paint_reservation();
    }

    /// Replaces the compact cache with the configured suffix of rendered bytes.
    pub fn rebuild_transcript_from_rendered(&mut self, bytes: &[u8]) {
        self.store.rebuild_transcript_from_rendered(bytes);
    }

    /// Returns the active trailing replaceable entry identity.
    #[must_use]
    pub fn replaceable_entry_id(&self) -> Option<u32> {
        self.store.replaceable_entry_id()
    }

    /// Refreshes folded-command summary positions from retained entries.
    pub fn refresh_folded_command_summary_indices(&mut self) {
        self.store.refresh_folded_command_summary_indices();
    }

    /// Rebuilds the compact cache from retained entries.
    pub fn rebuild_transcript_cache_from_entries(&mut self) {
        self.store.rebuild_transcript_cache_from_entries();
    }

    /// Rebuilds the compact cache while preserving the current visual epoch.
    pub fn rebuild_transcript_cache_after_structured_rewrite(&mut self) {
        self.store.rebuild_transcript_cache_after_structured_rewrite();
    }

    /// Reconciles a detached install against its complete source.
    pub fn reconcile_detached_install_source(&mut self, source: &[u8]) {
        self.store.reconcile_detached_install_source(source);
    }

    /// Applies the retained structured-byte cap.
    pub fn enforce_structured_retention(&mut self, protected_id: Option<u32>) {
        self.store.enforce_structured_retention(protected_id);
    }

    /// Applies structured retention and reports whether retained state changed.
    pub fn enforce_structured_retention_and_report(&mut self, protected_id: Option<u32>) -> bool {
        self.store.enforce_structured_retention_and_report(protected_id)
    }

    /// Next transcript entry identity.
    #[must_use]
    pub fn next_entry_id(&self) -> u32 {
        self.store.command.next_entry_id
    }

    /// Appends byte-shaped content using the unclassified fallback.
    pub fn append_raw_bytes_entry(&mut self, bytes: &[u8]) -> u32 {
        let entry_id = self.store.append_raw_bytes_entry(bytes);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Appends byte-shaped content with an explicit semantic class.
    pub fn append_raw_bytes_entry_classified(&mut self, bytes: &[u8], class: RawEntryClass) -> u32 {
        let entry_id = self.store.append_raw_bytes_entry_classified(bytes, class);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Appends byte-shaped content with an explicit timestamp.
    pub fn append_raw_bytes_entry_classified_at(
        &mut self,
        bytes: &[u8],
        class: RawEntryClass,
        created_at_ms: i64,
    ) -> u32 {
        let entry_id = self
            .store
            .append_raw_bytes_entry_classified_at(bytes, class, created_at_ms);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Inserts a classified raw entry immediately after an existing raw entry.
    pub fn insert_raw_bytes_entry_classified_after(
        &mut self,
        after_entry_id: u32,
        bytes: &[u8],
        class: RawEntryClass,
    ) -> Option<u32> {
        let entry_id = self
            .store
            .insert_raw_bytes_entry_classified_after(after_entry_id, bytes, class)?;
        self.mark_transcript_content_dirty_from(entry_id);
        Some(entry_id)
    }

    /// Inserts a classified raw entry at an index clamped to the retained entry count.
    pub fn insert_raw_bytes_entry_classified_at(&mut self, index: usize, bytes: &[u8], class: RawEntryClass) -> u32 {
        let entry_id = self.store.insert_raw_bytes_entry_classified_at(index, bytes, class);
        self.mark_transcript_content_dirty_from(entry_id);
        entry_id
    }

    /// Appends raw text to retained entries and the compact transcript cache.
    pub fn append_raw_transcript_entry(&mut self, text: &[u8]) -> u32 {
        let entry_id = self.store.append_raw_transcript_entry(text);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Appends classified raw text to retained entries and the compact cache.
    pub fn append_raw_transcript_entry_classified(&mut self, text: &[u8], class: RawEntryClass) -> u32 {
        let entry_id = self.store.append_raw_transcript_entry_classified(text, class);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Writes only compact-cache bytes for a structured entry.
    pub fn write_transcript_bytes(&mut self, text: &[u8], record: bool) {
        self.write_transcript_bytes_internal(text, record, None);
    }

    /// Writes compact-cache bytes attributed to an existing structured entry.
    pub fn write_transcript_bytes_from(&mut self, text: &[u8], record: bool, entry_id: u32) {
        self.write_transcript_bytes_internal(text, record, Some(entry_id));
    }

    fn write_transcript_bytes_internal(&mut self, text: &[u8], record: bool, dirty_entry_id: Option<u32>) {
        if text.is_empty() {
            return;
        }
        self.forget_shimmer();
        if record {
            self.store.transcript_cache_origin_untrimmed = false;
            append_capped_within_capacity(
                &mut self.store.transcript,
                text,
                self.store.max_transcript_bytes,
                &mut self.store.replaceable_last_line,
                &mut self.store.replaceable_start,
            );
            self.store.replaceable_last_line = false;
            self.store.replaceable_start = 0;
        }
        self.advance_cursor(text);
        if record {
            if let Some(entry_id) = dirty_entry_id {
                self.mark_transcript_content_dirty_from(entry_id);
            } else {
                self.mark_transcript_content_dirty();
            }
        } else {
            self.mark_transcript_dirty();
        }
    }

    /// Writes unknown raw bytes to retained entries and the compact cache.
    pub fn write_transcript(&mut self, text: &[u8], record: bool) -> u32 {
        self.write_transcript_classified(text, record, RawEntryClass::UnknownRaw)
    }

    /// Appends live stream bytes into one open [`RawEntryClass::UnknownRaw`]
    /// block instead of opening a new retained entry per chunk.
    ///
    /// Interactive turns stream many small deltas; each `write_transcript`
    /// call would otherwise become its own block and pick up the default
    /// blank-row gap between neighboring UnknownRaw blocks, which paints as
    /// one token per line.
    pub fn append_streaming_transcript(&mut self, text: &[u8]) -> u32 {
        if text.is_empty() {
            return 0;
        }
        let last = self.store.command.entries.last().map(|entry| {
            (
                entry.id(),
                matches!(
                    entry,
                    TranscriptEntry::RawBytes {
                        class: RawEntryClass::UnknownRaw,
                        inline_hidden: false,
                        ..
                    }
                ),
            )
        });
        if let Some((entry_id, true)) = last {
            if let Some(mut last) = self.store.command.entries.last_mut()
                && let TranscriptEntry::RawBytes { bytes, .. } = &mut *last
            {
                bytes.extend_from_slice(text);
            }
            self.write_transcript_bytes_from(text, true, entry_id);
            return entry_id;
        }
        self.write_transcript(text, true)
    }

    /// Writes classified raw bytes to retained entries and the compact cache.
    pub fn write_transcript_classified(&mut self, text: &[u8], record: bool, class: RawEntryClass) -> u32 {
        if text.is_empty() {
            return 0;
        }
        if !record {
            self.write_transcript_bytes(text, false);
            return 0;
        }
        let previous_entry_ids = self.retained_entry_ids();
        self.forget_shimmer();
        let start_row = self.store.cursor_row;
        let start_col = self.store.cursor_col;
        let entry_id = self.store.write_recorded_transcript_classified_atomic(text, class);
        self.store.cursor_row = start_row;
        self.store.cursor_col = start_col;
        self.advance_cursor(text);
        self.reconcile_after_retained_mutation(&previous_entry_ids, "atomic_recorded_transcript_append");
        self.mark_transcript_content_dirty_from(entry_id);
        entry_id
    }

    /// Writes one turn-level cancellation notice to the transcript.
    pub fn write_turn_cancellation(&mut self, record: bool) -> u32 {
        let styles = self.store.command.command_output_render.styles;
        let line = lifecycle_terminal_line(styles, ToolOutcomeKind::Cancelled, b"Cancelled");
        self.write_transcript_classified(&line, record, RawEntryClass::TurnCancellation)
    }

    /// Rebuilds the compact cache and requests a diagnostic repaint.
    pub fn reconstructive_paint(&mut self) {
        self.store.ensure_paint_reservation();
        self.store.rebuild_transcript_cache_from_entries();
        self.recompute_cursor_from_transcript();
        self.viewport.pending_scroll_compact = false;
        self.invalidate_transcript_anchor("reconstructive_paint");
        self.viewport.viewport_clear_pending = true;
        self.store.reconciliation = Some((TranscriptSourceRewriteMode::Strict, "reconstructive_paint"));
        self.mark_transcript_dirty();
        if self.layout.rows() > 0 {
            let top = if self.viewport.owned_top_row == 0 || self.viewport.owned_top_row > self.layout.rows() {
                1
            } else {
                self.viewport.owned_top_row
            };
            let _ = self.record_frame_invalidation(FrameInvalidationRange {
                reason: crate::paint_plan::FrameInvalidationReason::DiagnosticWipe,
                top,
                bottom: self.layout.rows(),
            });
        }
    }

    /// Appends a replaceable raw line and advances the logical cursor.
    pub fn append_replaceable_transcript_line(&mut self, text: &[u8]) -> u32 {
        if text.is_empty() {
            return 0;
        }
        let start_row = self.store.cursor_row;
        let entry_id = self.store.append_replaceable_transcript_line_silent(text);
        self.advance_cursor(text);
        self.store.replaceable_row = start_row;
        self.mark_transcript_content_dirty_from(entry_id);
        entry_id
    }

    /// Appends a classified replaceable raw line.
    pub fn append_replaceable_transcript_line_classified(&mut self, text: &[u8], class: RawEntryClass) -> u32 {
        let entry_id = self.append_replaceable_transcript_line(text);
        self.store.set_raw_entry_class(entry_id, class);
        entry_id
    }

    /// Replaces the active trailing line and recomputes cursor geometry.
    pub fn replace_trailing_transcript_line(&mut self, text: &[u8]) -> bool {
        if !self.store.replace_trailing_transcript_line_silent(text) {
            return false;
        }
        self.recompute_cursor_from_transcript();
        self.mark_transcript_content_dirty();
        true
    }

    /// Appends a replaceable line without cursor or paint updates.
    pub fn append_replaceable_transcript_line_silent(&mut self, text: &[u8]) -> u32 {
        self.store.append_replaceable_transcript_line_silent(text)
    }

    /// Appends a classified replaceable line without cursor or paint updates.
    pub fn append_replaceable_transcript_line_silent_classified(&mut self, text: &[u8], class: RawEntryClass) -> u32 {
        self.store
            .append_replaceable_transcript_line_silent_classified(text, class)
    }

    /// Replaces the active trailing line without cursor or paint updates.
    pub fn replace_trailing_transcript_line_silent(&mut self, text: &[u8]) -> bool {
        self.store.replace_trailing_transcript_line_silent(text)
    }

    /// Replaces an existing raw entry while retaining its semantic class.
    pub fn update_raw_bytes_entry(&mut self, entry_id: u32, bytes: &[u8]) -> bool {
        let updated = self.store.update_raw_bytes_entry(entry_id, bytes);
        if updated {
            let rendered_flow = self.prepare_transcript_source(None).bytes;
            self.reconcile_transcript_commit_source_with_rewrite_mode(
                &rendered_flow,
                true,
                "raw entry replacement",
                TranscriptSourceRewriteMode::Strict,
            );
            self.mark_transcript_content_dirty_from(entry_id);
        }
        updated
    }

    /// Changes the semantic class of one raw entry.
    pub fn set_raw_entry_class(&mut self, entry_id: u32, class: RawEntryClass) -> bool {
        let updated = self.store.set_raw_entry_class(entry_id, class);
        if updated {
            self.mark_transcript_content_dirty_from(entry_id);
        }
        updated
    }

    /// Returns one raw entry's semantic class.
    #[must_use]
    pub fn raw_entry_class(&self, entry_id: u32) -> Option<RawEntryClass> {
        self.store.raw_entry_class(entry_id)
    }

    /// Returns one tool-status label without trailing line terminators.
    #[must_use]
    pub fn tool_status_entry_label(&self, entry_id: u32) -> Option<&[u8]> {
        self.store.tool_status_entry_label(entry_id)
    }

    /// Appends a dim turn-duration and token-accounting row.
    pub fn append_turn_summary_entry(&mut self, summary: &TurnSummary) -> u32 {
        let line = format_turn_summary_line(summary);
        let styles = self.retained_transcript_styles();
        let mut entry = Vec::with_capacity(styles.dim_style.len() + line.len() + styles.reset_style.len() + 1);
        entry.extend_from_slice(styles.dim_style);
        entry.extend_from_slice(line.as_bytes());
        entry.extend_from_slice(styles.reset_style);
        entry.push(b'\n');
        let entry_id = self
            .store
            .append_raw_transcript_entry_classified(&entry, RawEntryClass::TurnSummary);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Appends an owned user turn.
    pub fn append_user_turn_owned(&mut self, turn: UserTurn) -> u32 {
        let entry_id = self.store.append_user_turn_owned(turn);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Appends an owned user turn and its selected skill metadata.
    pub fn append_user_turn_owned_with_skill_tokens(&mut self, turn: UserTurn, skill_tokens: &[SkillTokenSpan]) -> u32 {
        let entry_id = self.store.append_user_turn_owned_with_skill_tokens(turn, skill_tokens);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Renders and records one user turn as a single runtime mutation.
    ///
    /// # Errors
    ///
    /// Returns [`TranscriptRuntimeError::PaintGuardViolated`] during paint.
    pub fn write_user_prompt_card(
        &mut self,
        user: UserTurn,
        has_prior_turns: bool,
        skill_tokens: &[SkillTokenSpan],
    ) -> Result<u32, TranscriptRuntimeError> {
        self.assert_can_mutate_transcript()?;
        let previous_entry_ids = self.retained_entry_ids();
        let entry_id = self.store.write_user_prompt_card(user, has_prior_turns, skill_tokens);
        let prepared_source =
            self.reconcile_after_retained_mutation_with_source(&previous_entry_ids, "atomic_user_prompt_append");
        self.forget_shimmer();
        self.mark_transcript_content_dirty_from(entry_id);
        if let Some(mut source) = prepared_source {
            source.ensure_line_index();
            let cached = CachedCompactTranscriptSource {
                source,
                content_revision: self.full_transcript_content_revision,
                columns: self.layout.cols(),
                presentation_mode: self.store.presentation_mode,
                collapse_tool_calls: self.store.collapse_tool_calls,
                has_committed_frame: self.has_committed_frame,
            };
            self.compact_transcript_source_cache.insert(cached);
        }
        Ok(entry_id)
    }

    /// Opens an empty assistant turn.
    pub fn append_assistant_turn_entry(&mut self) -> u32 {
        let entry_id = self.store.append_assistant_turn_entry();
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Appends a completed assistant table.
    pub fn append_assistant_table_owned(&mut self, table: TablePayload) -> u32 {
        let entry_id = self.store.append_assistant_table_owned(table);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Appends a completed assistant code block.
    pub fn append_assistant_code_block_owned(&mut self, block: CodeBlockPayload) -> u32 {
        let entry_id = self.store.append_assistant_code_block_owned(block);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Appends a completed assistant thematic rule.
    pub fn append_assistant_thematic_rule(&mut self) -> u32 {
        let entry_id = self.store.append_assistant_thematic_rule();
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Looks up mutable streamed assistant segments.
    pub fn lookup_assistant_segments(&mut self, entry_id: u32) -> Option<AssistantSegmentsMut<'_>> {
        self.store.lookup_assistant_segments(entry_id)
    }

    /// Returns mutable segments for the trailing assistant turn.
    pub fn tail_assistant_segments(&mut self) -> Option<AssistantSegmentsMut<'_>> {
        self.store.tail_assistant_segments()
    }

    /// Returns the identity captured with the current committed source.
    #[must_use]
    pub fn committed_retention_identity(&self) -> Option<&RetentionIdentity> {
        (!matches!(self.transcript_commit_state, TranscriptCommitState::Invalid))
            .then_some(&self.committed_retention_identity)
    }

    /// Returns whether a committed retention source can participate in rewrite publication.
    #[must_use]
    pub fn has_committed_retention_source(&self) -> bool {
        self.committed_retention_identity()
            .is_some_and(|identity| !identity.lines.is_empty())
            && self.retention_source_cols().is_some()
    }

    /// Returns the history-floor visual offset for the committed projection.
    #[must_use]
    pub fn committed_history_visual_offset(&self) -> u32 {
        match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => 0,
            TranscriptCommitState::Stable(anchor) => anchor.history_visual_offset,
            TranscriptCommitState::Recovering(receipt) => receipt.accepted_history_visual_offset,
        }
    }

    fn committed_flow_prefix(&self, bytes: &[u8]) -> bool {
        match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => true,
            TranscriptCommitState::Stable(anchor) => bytes.starts_with(&anchor.flow),
            TranscriptCommitState::Recovering(receipt) => bytes.starts_with(&receipt.flow),
        }
    }

    /// Returns the width of the committed inline source.
    #[must_use]
    pub fn retention_source_cols(&self) -> Option<u16> {
        if self.full_transcript_active() {
            return None;
        }
        let columns = match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => return None,
            TranscriptCommitState::Stable(_) => {
                if self.full_transcript_active() && self.full_transcript_open_cols > 0 {
                    self.full_transcript_open_cols
                } else {
                    self.committed_frame_layout.terminal_cols
                }
            }
            TranscriptCommitState::Recovering(receipt) => receipt.attempt_cols,
        };
        (columns != 0).then_some(columns)
    }

    /// Reconstructs the source captured with the current committed projection.
    #[must_use]
    pub fn prepare_committed_retention_source(&self) -> Option<TranscriptPreparationSource> {
        let columns = self.retention_source_cols()?;
        let flow = match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => return None,
            TranscriptCommitState::Stable(anchor) => &anchor.flow,
            TranscriptCommitState::Recovering(receipt) => &receipt.flow,
        };
        let mut source = crate::source_preparation::prepare_indexed_full_transcript_window_source_interruptible::<
            fn() -> bool,
        >(flow.clone(), columns, None)
        .expect("no checkpoint can report pending input");
        source.line_provenance = self.committed_retention_identity.lines.clone();
        source.publication_entries = self.committed_retention_identity.publication_entries.clone();
        Some(source)
    }

    /// Reconstructs the committed source with bounded interruption checks.
    pub fn prepare_committed_retention_source_interruptible<F>(
        &self,
        checkpoint: Option<&mut crate::build_checkpoint::BuildCheckpoint<F>>,
    ) -> Result<Option<TranscriptPreparationSource>, crate::build_checkpoint::BuildCheckpointError>
    where
        F: FnMut() -> bool,
    {
        let Some(columns) = self.retention_source_cols() else {
            return Ok(None);
        };
        let flow = match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => return Ok(None),
            TranscriptCommitState::Stable(anchor) => anchor.flow.clone(),
            TranscriptCommitState::Recovering(receipt) => receipt.flow.clone(),
        };
        let mut source = crate::source_preparation::prepare_indexed_full_transcript_window_source_interruptible(
            flow, columns, checkpoint,
        )?;
        source.line_provenance = self.committed_retention_identity.lines.clone();
        source.publication_entries = self.committed_retention_identity.publication_entries.clone();
        Ok(Some(source))
    }

    pub(crate) fn rebase_retained_transcript(
        &mut self,
        mapping: &RetentionRebase<'_>,
        retained_identity: RetentionIdentity,
    ) {
        let retained = mapping.retained_source();
        match &mut self.transcript_commit_state {
            TranscriptCommitState::Invalid => return,
            TranscriptCommitState::Stable(anchor) => {
                let old_start = mapping
                    .before_source()
                    .byte_at_visual_offset(anchor.history_visual_offset);
                let new_start = retained.byte_at_visual_offset(mapping.visual(anchor.history_visual_offset));
                anchor.flow_materialized &=
                    mapping.before_source().bytes.get(old_start..) == retained.bytes.get(new_start..);
                if !anchor.flow_materialized {
                    anchor.normal_buffer_recovery_pending = true;
                }
                anchor.flow = retained.bytes[..mapping.byte(anchor.flow.len())].to_vec();
                anchor.visual_offset = mapping.visual(anchor.visual_offset);
                anchor.history_visual_offset =
                    retained_history_offset(mapping, &retained_identity, anchor.history_visual_offset);
                anchor.total_visual_rows = mapping.visual(anchor.total_visual_rows);
                anchor.selection = rebase_retention_selection(anchor.selection, mapping);
                anchor.measured_history_origin =
                    rebase_retention_history_origin(anchor.measured_history_origin, mapping);
            }
            TranscriptCommitState::Recovering(receipt) => {
                if let Some(end) = receipt.materialized_flow_len {
                    let old_start = mapping
                        .before_source()
                        .byte_at_visual_offset(receipt.materialized_visual_offset);
                    let new_start = retained.byte_at_visual_offset(mapping.visual(receipt.materialized_visual_offset));
                    let new_end = mapping.byte(end);
                    if old_start > end
                        || new_start > new_end
                        || mapping.before_source().bytes.get(old_start..end) != retained.bytes.get(new_start..new_end)
                    {
                        receipt.materialized_flow_len = None;
                        receipt.presentation_valid = false;
                    }
                }
                receipt.flow = retained.bytes[..mapping.byte(receipt.flow.len())].to_vec();
                receipt.remaining_semantic_rows = mapping
                    .visual(
                        receipt
                            .accepted_history_visual_offset
                            .saturating_add(receipt.remaining_semantic_rows),
                    )
                    .saturating_sub(mapping.visual(receipt.accepted_history_visual_offset));
                receipt.remaining_semantic_progress_rows = mapping
                    .visual(
                        receipt
                            .accepted_visual_offset
                            .saturating_add(receipt.remaining_semantic_progress_rows),
                    )
                    .saturating_sub(mapping.visual(receipt.accepted_visual_offset));
                receipt.materialized_visual_rows = u16::try_from(
                    mapping
                        .visual(
                            receipt
                                .materialized_visual_offset
                                .saturating_add(u32::from(receipt.materialized_visual_rows)),
                        )
                        .saturating_sub(mapping.visual(receipt.materialized_visual_offset)),
                )
                .unwrap_or(u16::MAX);
                receipt.accepted_visual_offset = mapping.visual(receipt.accepted_visual_offset);
                receipt.accepted_history_visual_offset =
                    retained_history_offset(mapping, &retained_identity, receipt.accepted_history_visual_offset);
                receipt.attempt_visual_offset = mapping.visual(receipt.attempt_visual_offset);
                receipt.attempt_total_visual_rows = mapping.visual(receipt.attempt_total_visual_rows);
                receipt.materialized_visual_offset = mapping.visual(receipt.materialized_visual_offset);
                receipt.materialized_flow_len = receipt.materialized_flow_len.map(|len| mapping.byte(len));
                receipt.measured_history_origin =
                    rebase_retention_history_origin(receipt.measured_history_origin, mapping);
            }
        }
        if let Some(selection) = self.viewport.last_viewport_selection {
            let selection = rebase_retention_selection(selection, mapping);
            self.viewport.last_viewport_selection = Some(selection);
            self.viewport.last_visible_transcript_partial_skip_rows = selection.partial_skip_rows;
            self.viewport.last_visible_transcript_split_prefix_lines = selection.split_prefix_lines;
        }
        self.viewport.last_visible_transcript_start_line =
            mapping.line(self.viewport.last_visible_transcript_start_line);
        if self.viewport.last_visible_transcript_split_active {
            self.viewport.last_visible_transcript_split_suffix_start_line =
                mapping.line(self.viewport.last_visible_transcript_split_suffix_start_line);
        }
        self.committed_retention_identity = retained_identity;
    }

    /// Streams bytes into the trailing assistant turn or opens a new one.
    pub fn stream_assistant_chunk(&mut self, text: &[u8]) -> u32 {
        if text.is_empty() {
            return 0;
        }
        let mut shadow = self.store.clone();
        let mut prefix_trims = shadow.retention_prefix_trims.clone().unwrap_or_default();
        let (entry_id, retention_changed, trims) = shadow.stream_assistant_chunk_with_retention(text);
        prefix_trims.extend(trims);
        let authoritative_source = prepare_transcript_source(&shadow, None);
        if retention_changed {
            let _ = rebase_transcript_rewrite::<fn() -> bool>(self, &shadow, &prefix_trims, None);
        }
        self.store = shadow;
        self.store.retention_prefix_trims = None;
        self.reconcile_transcript_commit_source_with_rewrite_mode(
            &authoritative_source.bytes,
            false,
            "atomic_assistant_stream_append",
            TranscriptSourceRewriteMode::PreserveSameEpoch,
        );
        self.mark_transcript_content_dirty_from(entry_id);
        entry_id
    }

    fn retained_entry_ids(&self) -> Vec<u32> {
        self.entries().iter().map(TranscriptEntry::id).collect()
    }

    fn reconcile_after_retained_mutation(&mut self, previous_entry_ids: &[u32], reason: &'static str) {
        let _ = self.reconcile_after_retained_mutation_with_source(previous_entry_ids, reason);
    }

    fn reconcile_after_retained_mutation_with_source(
        &mut self,
        previous_entry_ids: &[u32],
        reason: &'static str,
    ) -> Option<TranscriptPreparationSource> {
        let prefix_trims = self.store.retention_prefix_trims.take().unwrap_or_default();
        let rendered_flow = prepare_transcript_source(self, None);
        let unchanged_prefix = prefix_trims.is_empty()
            && entry_id_prefix_preserved(previous_entry_ids, self.entries())
            && self.committed_flow_prefix(&rendered_flow.bytes);
        if self.has_committed_retention_source() && !unchanged_prefix {
            let shadow = self.store.clone();
            let _ = rebase_transcript_rewrite::<fn() -> bool>(self, &shadow, &prefix_trims, None);
        }
        let retained_prefix = entry_id_prefix_preserved(previous_entry_ids, self.entries());
        let rewrite_mode = if rebased_rewrite_mode(retained_prefix, &prefix_trims) {
            TranscriptSourceRewriteMode::PreserveSameEpoch
        } else {
            TranscriptSourceRewriteMode::Strict
        };
        self.reconcile_transcript_commit_source_with_rewrite_mode(
            &rendered_flow.bytes,
            !retained_prefix,
            reason,
            rewrite_mode,
        );
        let ordinary_source = self.store.pending_resume_source.is_none()
            && self
                .committed_retention_identity()
                .is_none_or(|identity| identity.publication_entries.is_empty());
        (prefix_trims.is_empty() && retained_prefix && unchanged_prefix && ordinary_source).then_some(rendered_flow)
    }

    /// Rewrites theme-owned retained ANSI colors and preserves compatible commit state.
    ///
    /// # Errors
    ///
    /// Returns [`TranscriptRuntimeError::PaintGuardViolated`] during paint.
    pub fn retint_entries_for_theme(
        &mut self,
        from: &trogonai_harness_text::theme::Theme,
        to: &trogonai_harness_text::theme::Theme,
    ) -> Result<(), TranscriptRuntimeError> {
        if from.light == to.light {
            return Ok(());
        }
        self.assert_can_mutate_transcript()?;
        if !self.store.retint_entries_for_theme(from, to) {
            return Ok(());
        }
        let rendered_flow = self.prepare_transcript_source(None).bytes;
        self.reconcile_transcript_commit_source_with_rewrite_mode(
            &rendered_flow,
            false,
            "theme retint",
            TranscriptSourceRewriteMode::PreserveSameEpoch,
        );
        self.mark_transcript_content_dirty();
        Ok(())
    }

    /// Returns the complete resume flow awaiting delayed publication.
    #[must_use]
    pub fn pending_resume_flow(&self) -> &[u8] {
        self.store.pending_resume_flow()
    }

    /// Prepares transcript bytes, preferring a pending resume source when set.
    #[must_use]
    pub fn prepare_transcript_source(&mut self, tracked_entry_id: Option<u32>) -> TranscriptPreparationSource {
        let _ = settle_transcript_publication::<fn() -> bool>(self, None);
        if let Some(source) = &self.store.pending_resume_source {
            return source.clone();
        }
        prepare_transcript_source(self, tracked_entry_id)
    }

    /// Returns a cached ordinary transcript source.
    #[must_use]
    pub fn cached_transcript_source(&mut self) -> TranscriptPreparationSource {
        self.cached_transcript_source_interruptible::<fn() -> bool>(None)
            .expect("no checkpoint can report pending input")
    }

    /// Prepares and caches an ordinary transcript source with bounded interruption checks.
    pub fn cached_transcript_source_interruptible<F>(
        &mut self,
        mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<TranscriptPreparationSource, BuildCheckpointError>
    where
        F: FnMut() -> bool,
    {
        settle_transcript_publication(self, checkpoint.as_deref_mut())?;
        if self.store.pending_resume_source.is_some()
            || self
                .committed_retention_identity()
                .is_some_and(|identity| !identity.publication_entries.is_empty())
        {
            return Ok(self.prepare_transcript_source(None));
        }

        let content_revision = self.full_transcript_content_revision;
        let columns = self.layout.cols();
        let presentation_mode = self.store.presentation_mode;
        let collapse_tool_calls = self.store.collapse_tool_calls;
        let has_committed_frame = self.has_committed_frame;
        if let Some(source) = self.compact_transcript_source_cache.find(
            content_revision,
            columns,
            presentation_mode,
            collapse_tool_calls,
            has_committed_frame,
        ) {
            source.preview.cursor_row = self.store.cursor_row;
            source.preview.cursor_col = self.store.cursor_col;
            source.preview.replaceable_row = self.store.replaceable_row;
            source.replaceable_row = self.store.replaceable_row;
            return Ok(source.clone());
        }

        let mut source = prepare_transcript_source_interruptible(self, None, None, None, checkpoint.as_deref_mut())?;
        source.ensure_line_index_interruptible(checkpoint)?;
        let cached = self
            .compact_transcript_source_cache
            .insert(CachedCompactTranscriptSource {
                source,
                content_revision,
                columns,
                presentation_mode,
                collapse_tool_calls,
                has_committed_frame,
            });
        Ok(cached.clone())
    }

    /// Returns the pending resume source after atomically preparing its line index.
    pub fn pending_resume_source_interruptible<F>(
        &mut self,
        mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Option<&TranscriptPreparationSource>, BuildCheckpointError>
    where
        F: FnMut() -> bool,
    {
        let Some(source) = self.store.pending_resume_source.as_ref() else {
            return Ok(None);
        };
        if source.columns != self.layout.cols() {
            let bytes = source.bytes.clone();
            let mut replacement =
                prepare_full_transcript_viewport_source_interruptible(self, bytes, checkpoint.as_deref_mut())?;
            replacement.ensure_line_index_interruptible(checkpoint)?;
            self.store.pending_resume_source = Some(replacement);
        } else if source.hard_line_starts.is_empty() {
            self.store
                .pending_resume_source
                .as_mut()
                .expect("pending resume source was checked")
                .ensure_line_index_interruptible(checkpoint)?;
        } else {
            crate::build_checkpoint::poll(checkpoint)?;
        }
        Ok(self.store.pending_resume_source.as_ref())
    }

    /// Prepares a focused or omitted source for one frame.
    pub fn prepare_transcript_source_for_frame_interruptible<F>(
        &mut self,
        focused_entry_id: Option<u32>,
        omitted_entry_id: Option<u32>,
        mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<TranscriptPreparationSource, BuildCheckpointError>
    where
        F: FnMut() -> bool,
    {
        settle_transcript_publication(self, checkpoint.as_deref_mut())?;
        prepare_transcript_source_interruptible(self, focused_entry_id, focused_entry_id, omitted_entry_id, checkpoint)
    }

    /// Sets command-output render styles.
    pub fn set_command_output_render_policy(&mut self, styles: Styles<'static>) {
        if self.retained_transcript_styles() == styles {
            return;
        }
        command_output_runtime::set_command_output_render_policy(&mut self.store.command, styles);
        self.mark_transcript_content_dirty();
    }

    /// Returns styles used for retained transcript rendering.
    #[must_use]
    pub fn retained_transcript_styles(&self) -> Styles<'_> {
        self.store.command.command_output_render.styles
    }

    /// Applies one recorded command-output chunk as one retained-state mutation.
    pub fn write_recorded_command_output_chunk_atomic(
        &mut self,
        styles: Styles<'static>,
        lifecycle_id: Option<&ToolLifecycleId>,
        stream: Stream,
        text: &[u8],
    ) -> Result<Option<u32>, TranscriptRuntimeError> {
        let previous_entry_ids = self.retained_entry_ids();
        let entry_id = self
            .store
            .write_recorded_command_output_chunk_atomic(styles, lifecycle_id, stream, text)?;
        self.reconcile_after_retained_mutation(&previous_entry_ids, "atomic_recorded_command_output_append");
        self.sync_command_output_paint();
        Ok(entry_id)
    }

    /// Seals recorded command output and rebuilds its compact projection atomically.
    pub fn flush_recorded_command_output_summary_atomic(
        &mut self,
        styles: Styles<'static>,
        lifecycle_id: Option<&ToolLifecycleId>,
    ) -> Result<(), TranscriptRuntimeError> {
        let previous_entry_ids = self.retained_entry_ids();
        let previous_full_anchor = self.full_transcript_anchor_entry_id();
        self.store
            .flush_recorded_command_output_summary_atomic(styles, lifecycle_id)?;
        if let Some(previous_anchor) = previous_full_anchor
            && !self.entries().iter().any(|entry| entry.id() == previous_anchor)
            && let Some(replacement) = self
                .store
                .command
                .command_output_blocks
                .iter()
                .find(|block| command_output_runtime::command_block_owns_entry(block, previous_anchor))
                .and_then(|block| block.entry_id)
        {
            self.retarget_full_transcript_anchor(replacement);
        }
        self.reconcile_after_retained_mutation(&previous_entry_ids, "atomic_recorded_command_output_consolidation");
        self.sync_command_output_paint();
        Ok(())
    }

    /// Writes one command-output chunk.
    pub fn write_command_output_chunk(
        &mut self,
        styles: Styles<'static>,
        stream: Stream,
        text: &[u8],
        record: bool,
    ) -> Result<(), TranscriptRuntimeError> {
        command_output_runtime::write_command_output_chunk(&mut self.store.command, styles, stream, text, record)?;
        self.sync_command_output_paint();
        Ok(())
    }

    /// Writes one command-output chunk for a tool lifecycle.
    pub fn write_command_output_chunk_for_lifecycle(
        &mut self,
        styles: Styles<'static>,
        lifecycle_id: Option<&ToolLifecycleId>,
        stream: Stream,
        text: &[u8],
        record: bool,
    ) -> Result<(), TranscriptRuntimeError> {
        command_output_runtime::write_command_output_chunk_for_lifecycle(
            &mut self.store.command,
            styles,
            lifecycle_id,
            stream,
            text,
            record,
        )?;
        self.sync_command_output_paint();
        Ok(())
    }

    /// Finishes the open command-output block.
    pub fn flush_command_output_summary(
        &mut self,
        styles: Styles<'static>,
        record: bool,
    ) -> Result<(), TranscriptRuntimeError> {
        command_output_runtime::flush_command_output_summary(&mut self.store.command, styles, record)?;
        self.sync_command_output_paint();
        Ok(())
    }

    /// Finishes the matching lifecycle's open command block.
    pub fn flush_command_output_summary_for_lifecycle(
        &mut self,
        styles: Styles<'static>,
        lifecycle_id: Option<&ToolLifecycleId>,
        record: bool,
    ) -> Result<(), TranscriptRuntimeError> {
        command_output_runtime::flush_command_output_summary_for_lifecycle(
            &mut self.store.command,
            styles,
            lifecycle_id,
            record,
        )?;
        self.sync_command_output_paint();
        Ok(())
    }

    /// Returns the open command block's lifecycle.
    #[must_use]
    pub fn open_command_output_lifecycle_id(&self) -> Option<&ToolLifecycleId> {
        command_output_runtime::open_command_output_lifecycle_id(&self.store.command)
    }

    /// Builds the normal terminal-frame sink from injected host capabilities.
    pub fn frame_sink<'a>(output: &'a dyn TerminalOutput, recorder: &'a mut dyn FrameRecorder) -> impl FrameSink + 'a {
        move |metrics: &mut Metrics, bytes: &[u8]| Self::write_frame_sink(output, recorder, metrics, bytes)
    }

    /// Writes a standalone terminal notification bell.
    pub fn write_notification_bell(
        output: &dyn TerminalOutput,
        recorder: &mut dyn FrameRecorder,
        metrics: &mut Metrics,
    ) -> FrameSinkWriteResult {
        Self::write_frame_sink(output, recorder, metrics, b"\x07")
    }

    fn write_frame_sink(
        output: &dyn TerminalOutput,
        recorder: &mut dyn FrameRecorder,
        metrics: &mut Metrics,
        bytes: &[u8],
    ) -> FrameSinkWriteResult {
        transcript_io::write_frame_bytes(output, recorder, metrics, bytes)
    }

    /// Writes a terminal tool-status row.
    pub fn write_completed_tool_status(&mut self, kind: ToolOutcomeKind, summary: &[u8], record: bool) {
        let _ = self.write_completed_tool_status_returning_entry_id(kind, summary, record);
    }

    /// Writes a terminal tool-status row and returns its retained identity.
    pub fn write_completed_tool_status_returning_entry_id(
        &mut self,
        kind: ToolOutcomeKind,
        summary: &[u8],
        record: bool,
    ) -> u32 {
        let line = format_historical_tool_status_line(self.retained_transcript_styles(), kind, summary);
        if !record {
            self.advance_cursor_for_unrecorded_write(&line);
            self.mark_transcript_dirty();
            return 0;
        }
        let entry_id = self
            .store
            .append_raw_transcript_entry_classified(&line, RawEntryClass::ToolStatus);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Renders a semantic notice into retained or cache-only presentation.
    pub fn write_notice(&mut self, notice: SemanticNotice, record: bool) {
        let changed = !notice.body.is_empty();
        self.store.write_notice(notice, record);
        if changed && record {
            self.mark_transcript_content_dirty();
        } else if changed {
            self.mark_transcript_dirty();
        }
    }

    /// Appends a semantic notice that its producer may replace.
    pub fn append_replaceable_semantic_notice(&mut self, notice: SemanticNotice) -> u32 {
        let entry_id = self.store.append_replaceable_semantic_notice_atomic(notice);
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Appends an immutable semantic notice.
    pub fn append_semantic_notice(&mut self, notice: SemanticNotice) -> u32 {
        let previous_entry_ids = self.retained_entry_ids();
        let entry_id = self.store.append_semantic_notice_atomic(notice);
        self.reconcile_after_retained_mutation(&previous_entry_ids, "atomic_semantic_notice_append");
        self.mark_transcript_content_dirty();
        entry_id
    }

    /// Replaces a producer-pinned semantic notice.
    pub fn replace_semantic_notice(
        &mut self,
        entry_id: u32,
        notice: SemanticNotice,
    ) -> Result<bool, TranscriptRuntimeError> {
        let replaced = self.store.replace_semantic_notice_atomic(entry_id, notice)?;
        if replaced {
            self.mark_transcript_content_dirty_from(entry_id);
        }
        Ok(replaced)
    }

    /// Returns the active transcript presentation depth.
    #[must_use]
    pub const fn transcript_presentation_depth(&self) -> TranscriptDepth {
        self.transcript_depth
    }

    /// Sets transcript presentation depth.
    pub fn set_transcript_presentation_depth(&mut self, depth: TranscriptDepth) -> bool {
        let current = self.transcript_depth;
        if current == depth {
            return false;
        }
        if matches!(current, TranscriptDepth::Inline) && !matches!(depth, TranscriptDepth::Inline) {
            self.full_transcript_open_content_revision = Some(self.full_transcript_content_revision);
            self.full_transcript_open_cols = self.layout.cols();
            self.full_transcript_open_rows = self.layout.rows();
            self.capture_full_transcript_anchor();
        }
        self.transcript_depth = depth;
        self.full_transcript_viewport =
            FullTranscriptViewportSnapshot::from_state(self.full_transcript_viewport.into_state().with_depth(depth));
        if matches!(depth, TranscriptDepth::Inline) {
            self.full_transcript_open_content_revision = None;
            self.full_transcript_open_cols = 0;
            self.full_transcript_open_rows = 0;
            self.full_transcript_primary_recovery_entry_id = None;
        }
        self.mark_transcript_dirty();
        true
    }

    /// Classifies how the primary transcript band should be restored on close.
    #[must_use]
    pub fn full_transcript_primary_restore(&self) -> FullTranscriptPrimaryRestore {
        let Some(open_revision) = self.full_transcript_open_content_revision else {
            return FullTranscriptPrimaryRestore::Changed;
        };
        let same_geometry = self.full_transcript_open_cols == self.layout.cols()
            && self.full_transcript_open_rows == self.layout.rows();
        let needs_repair = !same_geometry || self.terminal_reset_pending || self.resize_history_row_delta.is_some();
        match (open_revision == self.full_transcript_content_revision, needs_repair) {
            (true, false) => FullTranscriptPrimaryRestore::Exact,
            (true, true) => FullTranscriptPrimaryRestore::Resized,
            (false, false) => FullTranscriptPrimaryRestore::Changed,
            (false, true) => FullTranscriptPrimaryRestore::ChangedResized,
        }
    }

    /// Builds a clear-and-replay document beginning at the opening anchor.
    pub fn prepare_restored_primary_transcript_recovery(&self) -> Result<Option<Vec<u8>>, TranscriptRuntimeError> {
        let Some(anchor_entry_id) = self.full_transcript_primary_recovery_entry_id else {
            return Ok(None);
        };
        let mut source = self.prepare_transcript_source_with_focused_entry(anchor_entry_id);
        source.ensure_line_index();
        let start_line = source
            .tracked_entry_start_line
            .or_else(|| full_transcript_recovery_predecessor_start_line(&source.line_provenance, anchor_entry_id));
        let Some(start_line) = start_line else {
            return Ok(None);
        };
        if start_line >= source.transcript_visible_lines.len()
            || source.transcript_visible_lines.len() != source.transcript_line_visual_rows.len()
        {
            return Ok(None);
        }
        let replay = transcript_painter::prepare_reset_replay_document(
            transcript_painter::TranscriptPaintContext {
                layout: self.layout,
                replaceable_last_line: self.store.replaceable_last_line,
                replaceable_start: self.store.replaceable_start,
                replaceable_row: self.store.replaceable_row,
            },
            &source.bytes,
            &source.transcript_visible_lines[start_line..],
            &source.transcript_line_visual_rows[start_line..],
            source.hard_lines_end_with_newline,
            self.layout.rows().saturating_sub(self.layout.content_bottom()),
        )?;
        let mut recovery = b"\x1b[0m\x1b[2J\x1b[H".to_vec();
        recovery.extend_from_slice(&replay);
        Ok(Some(recovery))
    }

    /// Retains the primary transcript band and requests only footer repaint.
    pub fn retain_restored_primary_transcript(&mut self) {
        self.transcript_band_dirty = false;
        self.render_requests.clear_reason(Reason::Transcript);
        self.render_requests.request(Reason::Footer);
    }

    /// Clears resize debt before repainting the restored primary band.
    pub fn repaint_restored_primary_transcript_after_resize(&mut self) {
        self.terminal_reset_pending = false;
        self.resize_history_row_delta = None;
        self.pending_resize_observation = None;
        self.render_requests.acknowledge_settled_resize_commit();
        self.invalidate_transcript_anchor("full transcript restored resized primary");
    }

    fn capture_full_transcript_anchor(&mut self) {
        self.full_transcript_viewport =
            FullTranscriptViewportSnapshot::from_state(self.full_transcript_viewport.into_state().clear_anchor());
        let fallback = self.primary_recovery_fallback_entry_id();
        self.full_transcript_primary_recovery_entry_id = fallback;
        let Some(selection) = self.viewport.last_viewport_selection else {
            return;
        };
        let provenance = match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => &[][..],
            TranscriptCommitState::Stable(anchor) => anchor.row_provenance.as_slice(),
            TranscriptCommitState::Recovering(receipt) => receipt.row_provenance.as_slice(),
        };
        let source_entry_id = provenance
            .iter()
            .find(|row| row.row >= selection.top_row)
            .and_then(|row| match row.source {
                crate::transcript_blocks::LineProvenance::Entry { entry_id, .. } => Some(entry_id),
                crate::transcript_blocks::LineProvenance::FoldedCommandOutput { entry_id, .. } => entry_id,
                crate::transcript_blocks::LineProvenance::BlockSeparator
                | crate::transcript_blocks::LineProvenance::BoundaryBlank
                | crate::transcript_blocks::LineProvenance::CappedContinuation
                | crate::transcript_blocks::LineProvenance::Unattributed
                | crate::transcript_blocks::LineProvenance::EmptyTranscript => None,
            });
        let anchor_entry_id = source_entry_id.map(|source_id| {
            self.store
                .command
                .tool_details
                .iter()
                .find(|detail| detail.command_output_entry_id == Some(source_id))
                .map_or(source_id, |detail| detail.entry_id)
        });
        self.full_transcript_primary_recovery_entry_id = source_entry_id.or(fallback);
        self.full_transcript_viewport = FullTranscriptViewportSnapshot::from_state(
            self.full_transcript_viewport
                .into_state()
                .capture_anchor(anchor_entry_id.map(EntryId::new)),
        );
    }

    fn primary_recovery_fallback_entry_id(&self) -> Option<u32> {
        let entries = self.entries();
        let retained_entries = entries.len().min(usize::from(self.layout.rows()).max(1));
        entries
            .get(entries.len().checked_sub(retained_entries)?)
            .map(TranscriptEntry::id)
    }

    /// Captures the full-transcript viewport for a later runtime rebuild.
    #[must_use]
    pub const fn snapshot_full_transcript_viewport(&self) -> FullTranscriptViewportSnapshot {
        self.full_transcript_viewport
    }

    /// Restores a full-transcript viewport after rebuilding transcript state.
    pub fn restore_full_transcript_viewport(&mut self, snapshot: FullTranscriptViewportSnapshot) {
        self.transcript_depth = snapshot.depth;
        self.full_transcript_viewport = snapshot;
        self.mark_transcript_dirty();
    }

    /// Returns whether full-transcript presentation is active.
    #[must_use]
    pub fn full_transcript_active(&self) -> bool {
        !matches!(self.transcript_depth, TranscriptDepth::Inline)
    }

    /// Requests a viewport measured from the transcript tail.
    pub fn request_tail_viewport(&mut self, request: TailViewportPolicy) {
        let changed = self.tail_viewport_request != Some(request);
        self.tail_viewport_request = Some(request);
        self.tail_viewport_resolution = None;
        if changed && !matches!(self.transcript_commit_state, TranscriptCommitState::Invalid) {
            self.invalidate_transcript_anchor("tail viewport changed");
        }
    }

    /// Returns the most recently resolved tail-relative viewport.
    #[must_use]
    pub const fn resolved_tail_viewport(&self) -> Option<TailOffsetResolution> {
        self.tail_viewport_resolution
    }

    /// Closes full-transcript presentation without scheduling a repaint.
    pub fn close_full_transcript_state(&mut self) {
        self.transcript_depth = TranscriptDepth::Inline;
        self.full_transcript_viewport =
            FullTranscriptViewportSnapshot::from_state(self.full_transcript_viewport.into_state().closed());
        self.full_transcript_open_content_revision = None;
        self.full_transcript_open_cols = 0;
        self.full_transcript_open_rows = 0;
        self.full_transcript_primary_recovery_entry_id = None;
    }

    /// Returns the entry currently anchoring full-transcript presentation.
    #[must_use]
    pub const fn full_transcript_anchor_entry_id(&self) -> Option<u32> {
        self.full_transcript_viewport.anchor_entry_id
    }

    /// Retargets an existing full-transcript anchor without making it pending.
    pub fn retarget_full_transcript_anchor(&mut self, entry_id: u32) {
        self.full_transcript_viewport = FullTranscriptViewportSnapshot::from_state(
            self.full_transcript_viewport
                .into_state()
                .retarget_anchor(EntryId::new(entry_id)),
        );
    }

    const FULL_TRANSCRIPT_WHEEL_ROWS: u32 = 3;

    /// Scrolls full-transcript presentation by a wheel or page unit.
    pub fn scroll_full_transcript(&mut self, direction: MouseWheel, unit: FullTranscriptScrollUnit) {
        let rows = match unit {
            FullTranscriptScrollUnit::Wheel => Self::FULL_TRANSCRIPT_WHEEL_ROWS,
            FullTranscriptScrollUnit::Page => self.full_transcript_page_rows(),
        };
        let direction = match direction {
            MouseWheel::Up => ScrollDirection::Up,
            MouseWheel::Down => ScrollDirection::Down,
        };
        self.full_transcript_viewport = FullTranscriptViewportSnapshot::from_state(
            self.full_transcript_viewport.into_state().scroll(direction, rows),
        );
    }

    pub(crate) fn full_transcript_page_rows(&self) -> u32 {
        let first_row = self.viewport.owned_top_row.max(1);
        if self.layout.content_bottom() >= first_row {
            u32::from(self.layout.content_bottom() - first_row + 1).max(1)
        } else {
            1
        }
    }

    /// Resets command-output display state.
    pub fn reset_command_output_display(&mut self, reason: &'static str) {
        let removes_provisional = self
            .store
            .command
            .command_output_display
            .open_command_block
            .and_then(|index| self.store.command.command_output_blocks.get(index))
            .is_some_and(|block| block.entry_id.is_none());
        command_output_runtime::reset_command_output_display(&mut self.store.command);
        if removes_provisional {
            self.invalidate_transcript_anchor(reason);
        }
    }

    /// Returns structured bytes retained for command-output blocks.
    #[must_use]
    pub fn retained_structured_bytes_for_command_output(&self) -> usize {
        self.store.retained_structured_bytes()
    }

    /// Prepares transcript bytes while omitting one active entry.
    #[must_use]
    pub fn prepare_transcript_source_omitting_entry(&self, omitted_entry_id: u32) -> TranscriptPreparationSource {
        prepare_transcript_source_omitting_entry(self, omitted_entry_id)
    }

    /// Prepares transcript bytes while focusing one entry row.
    #[must_use]
    pub fn prepare_transcript_source_with_focused_entry(&self, focused_entry_id: u32) -> TranscriptPreparationSource {
        prepare_transcript_source_with_focused_entry(self, focused_entry_id)
    }

    /// Builds a full-transcript viewport source from rendered bytes.
    #[must_use]
    pub fn prepare_full_transcript_viewport_source(&self, bytes: Vec<u8>) -> TranscriptPreparationSource {
        prepare_full_transcript_viewport_source(self, bytes)
    }

    /// Builds an uncached full-transcript projection at the current width.
    pub fn build_full_transcript_projection(
        &self,
        full_diff_resolver: Option<&dyn FullDiffResolver>,
    ) -> Result<Projection, TranscriptRuntimeError> {
        let depth = match self.transcript_depth {
            TranscriptDepth::Full => DetailDepth::Full,
            TranscriptDepth::Inline => DetailDepth::Review,
        };
        build_projection_for_depth_with_diff_resolver_interruptible::<fn() -> bool>(
            ProjectionBuild {
                entries: self.entries(),
                details: &self.store.command.tool_details,
                command_blocks: &self.store.command.command_output_blocks,
                styles: self.retained_transcript_styles(),
                columns: self.layout.cols(),
                anchor_entry_id: None,
                depth,
                full_diff_resolver,
            },
            None,
        )
        .map_err(TranscriptRuntimeError::from)
    }

    /// Returns a cached full-transcript projection at the active depth and width.
    pub fn cached_full_transcript_projection(
        &mut self,
        full_diff_resolver: Option<&dyn FullDiffResolver>,
    ) -> Result<&Projection, TranscriptRuntimeError> {
        self.cached_full_transcript_projection_interruptible::<fn() -> bool>(full_diff_resolver, None)
    }

    /// Returns a cached projection while allowing bounded rebuild work to stop for input.
    pub fn cached_full_transcript_projection_interruptible<F>(
        &mut self,
        full_diff_resolver: Option<&dyn FullDiffResolver>,
        mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<&Projection, TranscriptRuntimeError>
    where
        F: FnMut() -> bool,
    {
        self.prepare_full_transcript_projection_layout();
        let content_revision = match self.transcript_depth {
            TranscriptDepth::Full => self.full_transcript_content_revision,
            TranscriptDepth::Inline => self.full_transcript_review_revision,
        };
        let resolver = FullDiffResolverIdentity::of(full_diff_resolver);
        let cols = self.layout.cols();

        let hit = self.active_projection_cache().find(content_revision, cols, resolver);
        if let Some(index) = hit {
            return Ok(&self.active_projection_cache().entries[index]
                .as_ref()
                .expect("the matching cache entry exists")
                .projection);
        }

        let candidate = self.active_projection_cache().incremental_candidate(cols, resolver);
        if let Some(candidate) = candidate {
            let rebuild_start = {
                let cached = self.active_projection_cache().entries[candidate]
                    .as_ref()
                    .expect("the incremental cache entry exists");
                let dirty_index = match cached.dirty {
                    ProjectionCacheDirty::Entry { index, .. } => index,
                    ProjectionCacheDirty::Clean | ProjectionCacheDirty::All => {
                        unreachable!("incremental candidates are exactly dirty entries")
                    }
                };
                if !cached_entry_prefix_matches(self.entries(), cached.entry_count, cached.prefix_last_entry_id) {
                    None
                } else {
                    tool_group_projection::incremental_rebuild_start(
                        self.entries(),
                        &self.store.command.tool_details,
                        dirty_index,
                    )
                    .map(|mut start_index| {
                        if start_index > 0 {
                            let previous_id = self.entries()[start_index - 1].id();
                            start_index = cached
                                .projection
                                .retained_context_entry_id(previous_id)
                                .and_then(|entry_id| self.transcript_entry_index(entry_id))
                                .and_then(|index| {
                                    tool_group_projection::incremental_rebuild_start(
                                        self.entries(),
                                        &self.store.command.tool_details,
                                        index,
                                    )
                                })
                                .unwrap_or(0);
                        }
                        start_index
                    })
                    .filter(|start_index| *start_index < cached.entry_count)
                }
            };

            if let Some(start_index) = rebuild_start {
                let mut suffix = self.build_full_transcript_projection_uncached_from(
                    full_diff_resolver,
                    start_index,
                    checkpoint.as_deref_mut(),
                )?;
                let replacement_entry_id = self.entries()[start_index].id();
                let entry_count = self.entries().len();
                let boundary = entry_prefix_boundary_id(self.entries(), entry_count);
                let cached = self.active_projection_cache_mut().entries[candidate]
                    .as_mut()
                    .expect("the incremental cache entry exists");
                if cached.projection.replace_from_entry(replacement_entry_id, &mut suffix) {
                    cached.content_revision = content_revision;
                    cached.entry_count = entry_count;
                    cached.prefix_last_entry_id = boundary;
                    cached.dirty = ProjectionCacheDirty::Clean;
                    return Ok(&self.active_projection_cache().entries[candidate]
                        .as_ref()
                        .expect("the updated cache entry exists")
                        .projection);
                }
            }
            self.active_projection_cache_mut().entries[candidate]
                .as_mut()
                .expect("the incremental cache entry exists")
                .dirty = ProjectionCacheDirty::All;
        }

        let replacement = self.build_full_transcript_projection_uncached(full_diff_resolver, checkpoint)?;
        let entry_count = self.entries().len();
        let cached = CachedFullTranscriptProjection {
            projection: replacement,
            content_revision,
            entry_count,
            prefix_last_entry_id: entry_prefix_boundary_id(self.entries(), entry_count),
            cols,
            resolver,
            dirty: ProjectionCacheDirty::Clean,
        };
        let index = self.active_projection_cache_mut().insert(cached);
        Ok(&self.active_projection_cache().entries[index]
            .as_ref()
            .expect("the inserted cache entry exists")
            .projection)
    }

    fn active_projection_cache(&self) -> &ProjectionCacheSet {
        match self.transcript_depth {
            TranscriptDepth::Full => &self.full_transcript_projection_cache.full,
            TranscriptDepth::Inline => &self.full_transcript_projection_cache.review,
        }
    }

    fn active_projection_cache_mut(&mut self) -> &mut ProjectionCacheSet {
        match self.transcript_depth {
            TranscriptDepth::Full => &mut self.full_transcript_projection_cache.full,
            TranscriptDepth::Inline => &mut self.full_transcript_projection_cache.review,
        }
    }

    fn prepare_full_transcript_projection_layout(&mut self) {
        self.full_transcript_viewport = FullTranscriptViewportSnapshot::from_state(
            self.full_transcript_viewport
                .into_state()
                .prepare_projection(self.layout.cols()),
        );
    }

    /// Selects and prepares the visible full-transcript surface for one area.
    pub async fn prepare_full_transcript_surface_paint(
        &mut self,
        projection: &mut Projection,
        capability: Option<&mut SessionChildCapability>,
        replay_store: Option<&dyn ReplaySpoolStore>,
        area: FrameRect,
    ) -> Result<FullTranscriptSurfacePaint, ProjectionRenderError> {
        self.prepare_full_transcript_surface_paint_interruptible::<fn() -> bool>(
            projection,
            capability,
            replay_store,
            area,
            None,
        )
        .await
    }

    /// Selects and prepares the full-transcript surface with bounded interruption checks.
    pub async fn prepare_full_transcript_surface_paint_interruptible<F>(
        &mut self,
        projection: &mut Projection,
        capability: Option<&mut SessionChildCapability>,
        replay_store: Option<&dyn ReplaySpoolStore>,
        area: FrameRect,
        checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<FullTranscriptSurfacePaint, ProjectionRenderError>
    where
        F: FnMut() -> bool,
    {
        let columns = self.layout.cols();
        let source_bytes = {
            let mut selector = ProjectionViewportSelector {
                viewport: &mut self.full_transcript_viewport,
            };
            full_transcript_screen::render_projection_viewport_source_with_selector_interruptible(
                projection,
                capability,
                replay_store,
                columns,
                area.height(),
                &mut selector,
                checkpoint,
            )
            .await?
        };
        let source = prepare_full_transcript_viewport_source(self, source_bytes);
        let prepared =
            transcript_painter::prepare_preselected_transcript_surface_paint_from_source_for_area(self, &source, area);
        Ok(FullTranscriptSurfacePaint { source, prepared })
    }

    /// Renders the full-transcript rows that fit in `visible_rows`.
    ///
    /// The window starts where the remembered viewport says, which is the tail
    /// unless the person scrolled, and choosing it updates that memory so the
    /// next frame keeps the same place. Stored results are read with no child
    /// capability or replay store, so one that only those could open shows its
    /// retained fallback instead.
    pub async fn render_full_transcript_window(
        &mut self,
        full_diff_resolver: Option<&dyn FullDiffResolver>,
        visible_rows: u16,
    ) -> Result<Vec<u8>, FullTranscriptWindowError> {
        self.prepare_full_transcript_projection_layout();
        let mut projection = self.build_full_transcript_projection(full_diff_resolver)?;
        let columns = self.layout.cols();
        let mut selector = ProjectionViewportSelector {
            viewport: &mut self.full_transcript_viewport,
        };
        Ok(full_transcript_screen::render_projection_viewport_source_with_selector(
            &mut projection,
            None,
            None,
            columns,
            visible_rows,
            &mut selector,
        )
        .await?)
    }

    fn build_full_transcript_projection_uncached<F>(
        &mut self,
        full_diff_resolver: Option<&dyn FullDiffResolver>,
        checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Projection, TranscriptRuntimeError>
    where
        F: FnMut() -> bool,
    {
        self.build_full_transcript_projection_uncached_from(full_diff_resolver, 0, checkpoint)
    }

    fn build_full_transcript_projection_uncached_from<F>(
        &mut self,
        full_diff_resolver: Option<&dyn FullDiffResolver>,
        start_index: usize,
        mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Projection, TranscriptRuntimeError>
    where
        F: FnMut() -> bool,
    {
        self.cached_full_transcript_relationships_interruptible(checkpoint.as_deref_mut())?;
        let relationships = &self
            .full_transcript_projection_cache
            .relationships
            .cached
            .as_ref()
            .expect("relationship caching succeeds before materialization")
            .projection;
        let entry_actions = tool_group_projection::materialize_expanded_relationships_range_interruptible(
            relationships,
            start_index,
            self.layout.cols(),
            SummaryStyle {
                marker_style: b"",
                text_style: self.retained_transcript_styles().dim_style,
                reset_style: self.retained_transcript_styles().reset_style,
            },
            checkpoint.as_deref_mut(),
        )
        .map_err(full_transcript_screen::ProjectionError::from)?;
        let depth = match self.transcript_depth {
            TranscriptDepth::Full => DetailDepth::Full,
            TranscriptDepth::Inline => DetailDepth::Review,
        };
        build_projection_for_depth_with_entry_actions_interruptible(
            ProjectionBuild {
                entries: &self.entries()[start_index..],
                details: &self.store.command.tool_details,
                command_blocks: &self.store.command.command_output_blocks,
                styles: self.retained_transcript_styles(),
                columns: self.layout.cols(),
                anchor_entry_id: None,
                depth,
                full_diff_resolver,
            },
            &entry_actions.entry_actions,
            checkpoint,
        )
        .map_err(TranscriptRuntimeError::from)
    }

    fn cached_full_transcript_relationships_interruptible<F>(
        &mut self,
        mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<(), TranscriptRuntimeError>
    where
        F: FnMut() -> bool,
    {
        let revision = self.full_transcript_content_revision;
        let cached_state = self
            .full_transcript_projection_cache
            .relationships
            .cached
            .as_ref()
            .map(|cached| {
                (
                    cached.dirty,
                    cached.content_revision,
                    cached.entry_count,
                    cached.prefix_last_entry_id,
                )
            });
        if let Some((ProjectionCacheDirty::Clean, cached_revision, _, _)) = cached_state
            && cached_revision == revision
        {
            return Ok(());
        }
        if let Some((ProjectionCacheDirty::Entry { index, .. }, _, entry_count, boundary)) = cached_state
            && cached_entry_prefix_matches(self.entries(), entry_count, boundary)
            && let Some(start_index) = tool_group_projection::incremental_rebuild_start(
                self.entries(),
                &self.store.command.tool_details,
                index,
            )
        {
            let mut suffix = tool_group_projection::build_expanded_relationships_interruptible(
                &self.entries()[start_index..],
                &self.store.command.tool_details,
                checkpoint.as_deref_mut(),
            )
            .map_err(full_transcript_screen::ProjectionError::from)?;
            let new_entry_count = self.entries().len();
            let new_boundary = entry_prefix_boundary_id(self.entries(), new_entry_count);
            let cached = self
                .full_transcript_projection_cache
                .relationships
                .cached
                .as_mut()
                .expect("the incremental relationship cache exists");
            if start_index <= cached.projection.entry_actions.len() {
                cached.projection.replace_suffix(start_index, &mut suffix);
                cached.content_revision = revision;
                cached.entry_count = new_entry_count;
                cached.prefix_last_entry_id = new_boundary;
                cached.dirty = ProjectionCacheDirty::Clean;
                return Ok(());
            }
        }

        let replacement = tool_group_projection::build_expanded_relationships_interruptible(
            self.entries(),
            &self.store.command.tool_details,
            checkpoint,
        )
        .map_err(full_transcript_screen::ProjectionError::from)?;
        let entry_count = self.entries().len();
        self.full_transcript_projection_cache.relationships.cached = Some(CachedFullTranscriptRelationships {
            projection: replacement,
            content_revision: revision,
            entry_count,
            prefix_last_entry_id: entry_prefix_boundary_id(self.entries(), entry_count),
            dirty: ProjectionCacheDirty::Clean,
        });
        Ok(())
    }

    /// Marks transcript content dirty from the store outward.
    pub fn mark_transcript_content_dirty(&mut self) {
        self.store.mark_transcript_content_dirty();
        self.full_transcript_content_revision = self.full_transcript_content_revision.wrapping_add(1);
        self.full_transcript_projection_cache.relationships.mark_dirty_all();
        self.full_transcript_projection_cache.full.mark_dirty_all();
        if self.store.command.command_output_display.open_command_block.is_none() {
            self.full_transcript_review_revision = self.full_transcript_review_revision.wrapping_add(1);
            self.full_transcript_projection_cache.review.mark_dirty_all();
        }
        self.mark_transcript_dirty();
    }

    /// Marks transcript structure dirty and invalidates the anchor.
    pub fn mark_transcript_structure_dirty(&mut self, reason: &'static str) {
        self.store.mark_transcript_content_dirty();
        self.full_transcript_content_revision = self.full_transcript_content_revision.wrapping_add(1);
        self.full_transcript_review_revision = self.full_transcript_review_revision.wrapping_add(1);
        self.full_transcript_projection_cache.relationships.mark_dirty_all();
        self.full_transcript_projection_cache.full.mark_dirty_all();
        self.full_transcript_projection_cache.review.mark_dirty_all();
        self.invalidate_transcript_anchor(reason);
        self.mark_transcript_dirty();
    }

    /// Marks transcript content dirty from one retained entry onward.
    pub fn mark_transcript_content_dirty_from(&mut self, entry_id: u32) {
        let Some(entry_index) = self.transcript_entry_index(entry_id) else {
            self.mark_transcript_content_dirty();
            return;
        };
        self.store.mark_transcript_content_dirty();
        self.full_transcript_content_revision = self.full_transcript_content_revision.wrapping_add(1);
        self.full_transcript_projection_cache
            .relationships
            .mark_dirty_from(entry_id, entry_index);
        self.full_transcript_projection_cache
            .full
            .mark_dirty_from(entry_id, entry_index);
        if self.store.command.command_output_display.open_command_block.is_none() {
            self.full_transcript_review_revision = self.full_transcript_review_revision.wrapping_add(1);
            self.full_transcript_projection_cache
                .review
                .mark_dirty_from(entry_id, entry_index);
        }
        self.mark_transcript_dirty();
    }

    /// Marks command-output transcript bytes dirty.
    pub fn mark_transcript_command_output_dirty(&mut self) {
        self.store.command.transcript_dirty = true;
        self.full_transcript_content_revision = self.full_transcript_content_revision.wrapping_add(1);
        self.full_transcript_projection_cache.relationships.mark_dirty_all();
        self.full_transcript_projection_cache.full.mark_dirty_all();
        self.mark_transcript_dirty();
    }

    /// Marks command-output bytes dirty from one retained entry onward.
    pub fn mark_transcript_command_output_dirty_from(&mut self, entry_id: u32) {
        let Some(entry_index) = self.transcript_entry_index(entry_id) else {
            self.mark_transcript_command_output_dirty();
            return;
        };
        self.store.command.transcript_dirty = true;
        self.full_transcript_content_revision = self.full_transcript_content_revision.wrapping_add(1);
        self.full_transcript_projection_cache
            .relationships
            .mark_dirty_from(entry_id, entry_index);
        self.full_transcript_projection_cache
            .full
            .mark_dirty_from(entry_id, entry_index);
        self.mark_transcript_dirty();
    }

    fn transcript_entry_index(&self, entry_id: u32) -> Option<usize> {
        self.store.command.entries.last_index_of(entry_id)
    }

    /// Invalidates the committed transcript anchor.
    pub fn invalidate_transcript_anchor(&mut self, reason: &'static str) {
        if let Some(identity) = self.committed_retention_identity()
            && (!identity.publication_entries.is_empty()
                || (self.full_transcript_active() && !identity.lines.is_empty()))
        {
            match &mut self.transcript_commit_state {
                TranscriptCommitState::Invalid => {}
                TranscriptCommitState::Stable(anchor) => {
                    anchor.flow_materialized = false;
                    anchor.normal_buffer_recovery_pending = true;
                    anchor.history_catchup_pending = true;
                }
                TranscriptCommitState::Recovering(receipt) => {
                    receipt.projection_rebase_pending = true;
                    receipt.materialized_flow_len = None;
                    receipt.presentation_valid = false;
                }
            }
            self.publication_projection_invalid = true;
            self.mark_transcript_dirty();
            let _ = reason;
            return;
        }
        self.reset_transcript_anchor(reason);
    }

    /// Clears committed projection state without deferring publication retention.
    pub fn reset_transcript_anchor(&mut self, _reason: &'static str) {
        self.publication_projection_invalid = false;
        self.transcript_commit_state = TranscriptCommitState::Invalid;
    }

    /// Reconciles committed projection state against a rewritten transcript source.
    pub fn reconcile_transcript_commit_source(
        &mut self,
        rendered_flow: &[u8],
        force_rebase: bool,
        reason: &'static str,
    ) {
        self.reconcile_transcript_commit_source_with_rewrite_mode(
            rendered_flow,
            force_rebase,
            reason,
            TranscriptSourceRewriteMode::Strict,
        );
    }

    /// Reconciles committed projection state under the requested rewrite policy.
    pub fn reconcile_transcript_commit_source_with_rewrite_mode(
        &mut self,
        rendered_flow: &[u8],
        force_rebase: bool,
        reason: &'static str,
        mode: TranscriptSourceRewriteMode,
    ) {
        let layout = self.layout;
        let resize_history_row_delta = self.resize_history_row_delta;
        let committed_frame_layout = self.committed_frame_layout;
        let preserve_publication = !force_rebase
            && mode == TranscriptSourceRewriteMode::PreserveSameEpoch
            && self
                .committed_retention_identity()
                .is_some_and(|identity| !identity.publication_entries.is_empty());
        match &mut self.transcript_commit_state {
            TranscriptCommitState::Invalid => {}
            TranscriptCommitState::Stable(anchor) => {
                if preserve_publication {
                    return;
                }
                let source_compatible = rendered_flow.starts_with(&anchor.flow);
                if force_rebase || !source_compatible {
                    if !force_rebase
                        && mode == TranscriptSourceRewriteMode::PreserveSameEpoch
                        && structured_rewrite_preserve_blocker(
                            layout,
                            resize_history_row_delta,
                            committed_frame_layout,
                            anchor,
                            rendered_flow,
                        )
                        .is_none()
                    {
                        anchor.normal_buffer_recovery_pending = true;
                        return;
                    }
                    self.invalidate_transcript_anchor(reason);
                }
            }
            TranscriptCommitState::Recovering(receipt) => {
                if !force_rebase && rendered_flow.starts_with(&receipt.flow) {
                    return;
                }
                receipt.measured_history_origin = None;
                if receipt.projection_rebase_pending
                    && !receipt.tracks_semantic_progress
                    && receipt.remaining_semantic_rows == 0
                    && receipt.remaining_semantic_progress_rows == 0
                    && !receipt.document_append_committed
                {
                    return;
                }
                receipt.remaining_semantic_rows = 0;
                receipt.remaining_semantic_progress_rows = 0;
                receipt.projection_rebase_pending = true;
                receipt.tracks_semantic_progress = false;
                receipt.document_append_committed = false;
            }
        }
    }

    /// Initializes viewport geometry at one start row.
    pub fn init_viewport(&mut self, requested_start_row: u16) {
        self.viewport.layout = self.layout;
        viewport_runtime::init_viewport(self, requested_start_row);
    }

    /// Initializes viewport geometry while reserving a minimum body height.
    pub fn init_viewport_with_reserved_rows(&mut self, requested_start_row: u16, min_body_rows: u16) {
        self.viewport.layout = self.layout;
        viewport_runtime::init_viewport_with_reserved_rows(self, requested_start_row, min_body_rows);
    }

    /// Reanchors after a full terminal reset and discards stale footer clears.
    pub fn request_terminal_reset(&mut self, footer_viewport: &mut FooterViewport) {
        let min_body_rows = self.viewport.min_visible_viewport_rows;
        self.viewport.reflow_clear_guard_rows = 0;
        self.resize_history_row_delta = None;
        self.viewport.viewport_clear_pending = false;
        self.render_requests.clear_pending_invalidations();
        footer_viewport.has_frame = false;
        footer_viewport.clear_external_invalidation();
        self.terminal_reset_pending = true;
        self.init_viewport_with_reserved_rows(1, min_body_rows);
    }

    /// Reanchors after resize and retains the measured history-row delta.
    pub fn request_terminal_reset_after_resize(
        &mut self,
        footer_viewport: &mut FooterViewport,
        history_row_delta: Option<i32>,
    ) {
        self.request_terminal_reset(footer_viewport);
        self.resize_history_row_delta = history_row_delta;
    }

    /// Reserves visible viewport rows for a minimum body height.
    pub fn reserve_visible_viewport_rows(&mut self, min_body_rows: u16) {
        viewport_runtime::reserve_visible_viewport_rows(self, min_body_rows);
    }

    /// Reanchors the viewport top row after layout changes.
    pub fn reanchor_top(&mut self, metrics: &mut Metrics) {
        viewport_runtime::reanchor_top(self, metrics);
    }

    /// Returns the terminal row occupied by one entry, when visible.
    #[must_use]
    pub fn row_for_entry_id(&self, entry_id: u32) -> Option<u16> {
        viewport_runtime::row_for_entry_id(self, entry_id)
    }

    /// Rows between transient assistant activity and the transcript tail.
    #[must_use]
    pub fn transient_assistant_gap_rows(&self) -> u16 {
        viewport_runtime::transient_assistant_gap_rows(self.entries())
    }

    /// Whether the idle footer needs bottom reservation rows.
    #[must_use]
    pub fn needs_idle_footer_bottom_reservation(&self) -> bool {
        viewport_runtime::needs_idle_footer_bottom_reservation(&self.viewport)
    }

    /// Gap rows reserved below an idle footer.
    #[must_use]
    pub fn idle_footer_gap_offset(&self) -> u16 {
        viewport_runtime::idle_footer_gap_offset(&self.viewport)
    }

    /// Gap rows reserved below a banner footer.
    #[must_use]
    pub fn banner_footer_gap_offset(&self) -> u16 {
        viewport_runtime::banner_footer_gap_offset(&self.viewport)
    }

    /// Bottom reservation rows preserved across paint.
    #[must_use]
    pub fn preserved_bottom_reservation_rows(&self) -> u16 {
        viewport_runtime::preserved_bottom_reservation_rows(&self.viewport, self.entries())
    }

    /// Footer top row for one extra input reservation.
    #[must_use]
    pub fn footer_top_row_for_extra(&self, extra: u16) -> u16 {
        viewport_runtime::footer_top_row_for_extra(&self.viewport, extra)
    }

    /// Clears active shimmer state and its retained paint trace.
    pub fn forget_shimmer(&mut self) {
        self.shimmer_active = false;
        self.shimmer_is_overlay = false;
        self.paint_trace.shimmer_row = None;
        self.paint_trace.shimmer_over_footer = false;
        self.paint_trace.shimmer_label_hash = 0;
    }

    /// Moves pending frame invalidations into the render-request snapshot.
    pub fn normalize_frame_invalidations(&mut self) {
        for range in self.frame_invalidations.ranges() {
            self.render_requests.request_invalidation(*range);
        }
        self.frame_invalidations = FrameInvalidationSet::default();
    }

    /// Prepares transcript surface paint from source for one frame area.
    pub fn prepare_transcript_surface_paint_from_source_for_frame(
        &mut self,
        source: &TranscriptPreparationSource,
        area: FrameRect,
        allow_projection_rebase: bool,
    ) -> PreparedTranscriptSurfacePaint {
        transcript_painter::prepare_transcript_surface_paint_from_source_for_frame(
            self,
            source,
            area,
            allow_projection_rebase,
        )
    }

    /// Marks the transcript band dirty and requests repaint.
    pub fn mark_transcript_dirty(&mut self) {
        self.transcript_band_dirty = true;
        self.render_requests.request(Reason::Transcript);
    }

    /// Records one explicit frame invalidation.
    pub fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), TranscriptRuntimeError> {
        if range.top == 0 || range.bottom == 0 || range.bottom < range.top {
            return Err(TranscriptRuntimeError::InvalidFrameInvalidationRange);
        }
        self.frame_invalidations
            .append(range)
            .map_err(TranscriptRuntimeError::from)?;
        self.render_requests.request_invalidation(range);
        Ok(())
    }

    /// Returns commit-state diagnostics.
    #[must_use]
    pub fn transcript_commit_diagnostic(&self) -> TranscriptCommitDiagnostic {
        match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => TranscriptCommitDiagnostic::default(),
            TranscriptCommitState::Stable(anchor) => TranscriptCommitDiagnostic {
                state: TranscriptCommitDiagnosticState::Stable,
                stable_start_line: Some(anchor.selection.start_line),
                visual_offset: committed_projection_visual_offset(anchor),
                layout_id: anchor.layout_id,
                remaining_inline_rows: 0,
                remaining_unplanned_scroll_rows: 0,
            },
            TranscriptCommitState::Recovering(receipt) => TranscriptCommitDiagnostic {
                state: TranscriptCommitDiagnosticState::Recovering,
                stable_start_line: None,
                visual_offset: receipt.accepted_visual_offset,
                layout_id: self.committed_frame_layout.layout_id,
                remaining_inline_rows: u32::from(receipt.remaining_resize_reflow_rows)
                    + receipt.remaining_semantic_rows,
                remaining_unplanned_scroll_rows: receipt.remaining_unplanned_scroll_rows,
            },
        }
    }

    /// Returns whether normal-buffer recovery is still pending.
    #[must_use]
    pub fn normal_buffer_recovery_pending(&self) -> bool {
        match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => false,
            TranscriptCommitState::Stable(anchor) => anchor.normal_buffer_recovery_pending,
            TranscriptCommitState::Recovering(receipt) => receipt.normal_buffer_recovery_pending,
        }
    }

    /// Returns whether history still needs to catch up to the viewport.
    #[must_use]
    pub fn history_catchup_pending(&self) -> bool {
        match &self.transcript_commit_state {
            TranscriptCommitState::Invalid | TranscriptCommitState::Recovering(_) => false,
            TranscriptCommitState::Stable(anchor) => anchor.history_catchup_pending,
        }
    }

    /// Returns whether native terminal history is active for the committed transcript.
    #[must_use]
    pub fn native_history_active(&self) -> bool {
        match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => false,
            TranscriptCommitState::Stable(anchor) => anchor.history_visual_offset > 0,
            TranscriptCommitState::Recovering(receipt) => receipt.accepted_history_visual_offset > 0,
        }
    }

    /// Prepares transcript surface paint for one solved area.
    pub fn prepare_transcript_surface_paint_for_area(&self, area: FrameRect) -> PreparedTranscriptSurfacePaint {
        transcript_painter::prepare_transcript_surface_paint_for_area(self, area)
    }

    /// Prepares transcript paint for one solved area while tracking an entry's row.
    pub fn prepare_transcript_surface_paint_for_area_tracking_entry(
        &mut self,
        area: FrameRect,
        entry_id: Option<u32>,
    ) -> PreparedTranscriptSurfacePaint {
        transcript_painter::prepare_transcript_surface_paint_for_area_tracking_entry(self, area, entry_id)
    }

    /// Prepares transcript surface paint from an existing source for one area.
    pub fn prepare_transcript_surface_paint_from_source_for_area(
        &self,
        source: &TranscriptPreparationSource,
        area: FrameRect,
    ) -> PreparedTranscriptSurfacePaint {
        transcript_painter::prepare_transcript_surface_paint_from_source_for_area(self, source, area)
    }

    /// Paints a prepared transcript snapshot into a frame surface.
    pub fn paint_prepared_transcript_into_surface(
        &self,
        surface: &mut FrameSurface,
        prepared: &PreparedTranscriptSurfacePaint,
    ) -> Result<(), TranscriptRuntimeError> {
        transcript_painter::paint_prepared_transcript_into_surface(self.layout, surface, prepared)
            .map(|_| ())
            .map_err(TranscriptRuntimeError::from)
    }

    /// Returns a neutral flow preview without footer reservation.
    #[must_use]
    pub fn preview_transcript_flow(&self) -> crate::frame_layout::TranscriptFlowPreview {
        preview_transcript_flow(self)
    }

    /// Plans transcript scrolling from one prepared paint.
    #[must_use]
    pub fn plan_transcript_scroll(&self, prepared: &PreparedTranscriptSurfacePaint) -> TranscriptScrollFacts {
        self.plan_transcript_scroll_for_frame(prepared, false, false)
    }

    /// Plans transcript scrolling for one frame.
    #[must_use]
    pub fn plan_transcript_scroll_for_frame(
        &self,
        prepared: &PreparedTranscriptSurfacePaint,
        footer_reservation_changed: bool,
        replay_displaced_footer_history: bool,
    ) -> TranscriptScrollFacts {
        let mut facts = self.plan_transcript_scroll_for_frame_inner(
            prepared,
            footer_reservation_changed,
            replay_displaced_footer_history,
            None,
        );
        if let Some(identity) = self.committed_retention_identity() {
            let restore_projection = self.publication_projection_invalid
                || self.committed_frame_layout.terminal_cols != self.layout.cols()
                || self.committed_frame_layout.terminal_rows != self.layout.rows()
                || facts.recovery_rebase
                || facts.recovery_projection_deferred;
            if !identity.publication_entries.is_empty()
                && (restore_projection || facts.finality_hold)
                && !self.terminal_reset_pending
            {
                facts.publication_hold = if restore_projection {
                    PublicationHold::Restore
                } else {
                    PublicationHold::Finality
                };
                if restore_projection {
                    facts.semantic_rows = 0;
                    facts.semantic_progress_rows = 0;
                    facts.planned_rows = self.planned_transcript_rows(
                        prepared,
                        facts.source_visual_offset,
                        facts.resize_reflow_rows,
                        0,
                        0,
                    );
                }
            }
        }
        facts
    }

    /// Plans transcript scrolling using the owning surface's current shadow grid.
    #[must_use]
    pub fn plan_transcript_scroll_for_frame_with_shadow_grid(
        &self,
        prepared: &PreparedTranscriptSurfacePaint,
        footer_reservation_changed: bool,
        replay_displaced_footer_history: bool,
        shadow_grid: &Grid,
    ) -> TranscriptScrollFacts {
        self.plan_transcript_scroll_for_frame_inner(
            prepared,
            footer_reservation_changed,
            replay_displaced_footer_history,
            Some(shadow_grid),
        )
    }

    fn plan_transcript_scroll_for_frame_inner(
        &self,
        prepared: &PreparedTranscriptSurfacePaint,
        footer_reservation_changed: bool,
        replay_displaced_footer_history: bool,
        shadow_grid: Option<&Grid>,
    ) -> TranscriptScrollFacts {
        let target_offset = prepared.source_visual_offset();
        let target_total_visual_rows = prepared.source_total_visual_rows();
        if self.terminal_reset_pending {
            return TranscriptScrollFacts {
                target_visual_offset: target_offset,
                recovery_rebase: true,
                ..TranscriptScrollFacts::default()
            };
        }
        match &self.transcript_commit_state {
            TranscriptCommitState::Recovering(receipt) => {
                self.plan_recovering_scroll(prepared, receipt, target_offset, target_total_visual_rows)
            }
            TranscriptCommitState::Invalid => {
                if !self.pending_resume_flow().is_empty() {
                    let semantic_rows = u32::from(frame_inline_scroll_budget(0, target_offset));
                    return TranscriptScrollFacts {
                        target_visual_offset: target_offset,
                        semantic_rows,
                        semantic_progress_rows: semantic_rows,
                        planned_rows: self.planned_transcript_rows(prepared, 0, 0, semantic_rows, semantic_rows),
                        source_compatible: true,
                        recovery_progress_compatible: true,
                        recovery_tracks_semantic_progress: true,
                        ..TranscriptScrollFacts::default()
                    };
                }
                TranscriptScrollFacts {
                    target_visual_offset: target_offset,
                    recovery_rebase: true,
                    ..TranscriptScrollFacts::default()
                }
            }
            TranscriptCommitState::Stable(anchor) => self.plan_stable_scroll(
                prepared,
                anchor,
                target_offset,
                target_total_visual_rows,
                footer_reservation_changed,
                replay_displaced_footer_history,
                shadow_grid,
            ),
        }
    }

    /// Prepares scroll facts for one frame, seeding resume presentation when needed.
    pub fn prepare_transcript_scroll_facts_for_frame(
        &mut self,
        source: &TranscriptPreparationSource,
        prepared: &mut PreparedTranscriptSurfacePaint,
        footer_reservation_changed: bool,
        replay_displaced_footer_history: bool,
    ) -> Result<TranscriptScrollFacts, TranscriptRuntimeError> {
        if self.borrows_pending_resume_source(source) {
            match &self.transcript_commit_state {
                TranscriptCommitState::Invalid => {
                    transcript_painter::seed_prepared_presentation_boundary(
                        prepared,
                        0,
                        transcript_painter::PresentationBoundary::default(),
                    );
                }
                TranscriptCommitState::Recovering(receipt)
                    if receipt.presentation_valid && receipt.materialized_flow_len.is_some() =>
                {
                    transcript_painter::seed_prepared_presentation_boundary(
                        prepared,
                        receipt.materialized_flow_len.unwrap_or(0),
                        transcript_painter::PresentationBoundary {
                            resume_bytes: receipt.presentation_resume_bytes.as_slice(),
                            cursor_col: receipt.cursor_col,
                            pending_wrap: receipt.presentation_pending_wrap,
                        },
                    );
                }
                TranscriptCommitState::Stable(_) | TranscriptCommitState::Recovering(_) => {}
            }
        }
        Ok(
            self.plan_transcript_scroll_for_frame(
                prepared,
                footer_reservation_changed,
                replay_displaced_footer_history,
            ),
        )
    }

    /// Resolves the transition target for one frame.
    pub fn resolve_transcript_transition_target_for_frame(
        &self,
        source: &TranscriptPreparationSource,
        prepared: &mut PreparedTranscriptSurfacePaint,
        target_layout: CommittedLayoutSnapshot,
        scroll_plan: FrameScrollPlan,
        scroll_facts: TranscriptScrollFacts,
        conditions: TranscriptTargetConditions,
    ) -> Result<ResolvedTranscriptTarget, TranscriptRuntimeError> {
        self.resolve_transcript_transition_target_for_frame_in_area(
            source,
            prepared,
            target_layout,
            target_layout.transcript_area,
            scroll_plan,
            scroll_facts,
            conditions,
        )
    }

    /// Resolves the transition target for one frame within a candidate area.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_transcript_transition_target_for_frame_in_area(
        &self,
        source: &TranscriptPreparationSource,
        prepared: &mut PreparedTranscriptSurfacePaint,
        target_layout: CommittedLayoutSnapshot,
        projection_area: FrameRect,
        scroll_plan: FrameScrollPlan,
        scroll_facts: TranscriptScrollFacts,
        conditions: TranscriptTargetConditions,
    ) -> Result<ResolvedTranscriptTarget, TranscriptRuntimeError> {
        let target_area = target_layout.transcript_area;
        if target_area.is_empty() != projection_area.is_empty()
            || (!target_area.is_empty()
                && (projection_area.top != target_area.top || projection_area.bottom > target_area.bottom))
        {
            return Err(TranscriptRuntimeError::InvalidTranscriptTransition);
        }
        scroll_plan
            .validate(self.layout.rows())
            .map_err(|_| TranscriptRuntimeError::InvalidFrameScrollPlan)?;
        if scroll_plan.requested_inline_advance_rows != u32::from(scroll_facts.planned_rows) {
            return Err(TranscriptRuntimeError::InvalidFrameScrollPlan);
        }
        let accepted = accepted_transcript_rows(
            scroll_plan,
            scroll_plan.terminal_scroll_rows,
            scroll_facts.resize_reflow_rows,
            scroll_facts.semantic_rows,
            scroll_facts.semantic_progress_rows,
        );
        let source_endpoint_cursor_row = prepared.cursor.row;
        let source_endpoint_cursor_col = prepared.cursor.col;
        let target = self.resolve_transition_target(
            source.bytes.as_slice(),
            prepared,
            TransitionTargetFrame::new(target_layout, scroll_plan).with_projection_area(projection_area),
            scroll_facts,
            accepted,
            conditions,
        )?;
        if !projection_area.is_empty() && target.selection.last_visible_row > projection_area.bottom {
            return Err(TranscriptRuntimeError::InvalidTranscriptTransition);
        }
        Ok(ResolvedTranscriptTarget {
            target,
            target_layout,
            scroll_plan,
            scroll_facts,
            accepted,
            source_endpoint_cursor_row,
            source_endpoint_cursor_col,
            destructive_invalidation: conditions.destructive_invalidation,
            activity_overlay_active: conditions.activity_overlay_active,
            borrows_pending_resume: self.borrows_pending_resume_source(source),
        })
    }

    /// Finalizes one transcript transition for a frame.
    pub fn finalize_transcript_transition_for_frame(
        &mut self,
        source: &TranscriptPreparationSource,
        prepared: &mut PreparedTranscriptSurfacePaint,
        target_layout: CommittedLayoutSnapshot,
        plan: &PaintPlan,
        scroll_plan: FrameScrollPlan,
        conditions: TranscriptTransitionConditions,
    ) -> Result<TranscriptTransition, TranscriptRuntimeError> {
        let scroll_facts = self.prepare_transcript_scroll_facts_for_frame(
            source,
            prepared,
            conditions.footer_reservation_changed,
            conditions.replay_displaced_footer_history,
        )?;
        let destructive_invalidation = transcript_area_has_destructive_invalidation(
            self.committed_frame_layout.transcript_area,
            plan.invalidation,
        );
        let resolved = self.resolve_transcript_transition_target_for_frame(
            source,
            prepared,
            target_layout,
            scroll_plan,
            scroll_facts,
            TranscriptTargetConditions {
                destructive_invalidation,
                activity_overlay_active: matches!(plan.activity, ActivityPlacement::OverlayEntry(_)),
            },
        )?;
        let mut plan = *plan;
        resolved.apply_to_paint_plan(&mut plan);
        self.seal_transcript_transition(source, prepared, &plan, resolved)
    }

    /// Seals a resolved transition target into an owned transition.
    pub fn seal_transcript_transition(
        &mut self,
        source: &TranscriptPreparationSource,
        prepared: &PreparedTranscriptSurfacePaint,
        plan: &PaintPlan,
        resolved: ResolvedTranscriptTarget,
    ) -> Result<TranscriptTransition, TranscriptRuntimeError> {
        resolved
            .scroll_plan
            .validate(self.layout.rows())
            .map_err(|_| TranscriptRuntimeError::InvalidFrameScrollPlan)?;
        let plan_layout = CommittedLayoutSnapshot::from_paint_plan(*plan);
        if plan_layout != resolved.target_layout
            || plan.viewport != resolved.target.selection
            || matches!(plan.activity, ActivityPlacement::OverlayEntry(_)) != resolved.activity_overlay_active
        {
            return Err(TranscriptRuntimeError::InvalidTranscriptTransition);
        }
        let destructive_invalidation = transcript_area_has_destructive_invalidation(
            self.committed_frame_layout.transcript_area,
            plan.invalidation,
        );
        if destructive_invalidation != resolved.destructive_invalidation
            || self.borrows_pending_resume_source(source) != resolved.borrows_pending_resume
        {
            return Err(TranscriptRuntimeError::InvalidTranscriptTransition);
        }
        match resolved.target.body_disposition {
            TranscriptBodyDisposition::Paint => {
                if prepared.selection != resolved.target.selection
                    || prepared.cursor.row != resolved.target.cursor_row
                    || prepared.cursor.col != resolved.target.cursor_col
                {
                    return Err(TranscriptRuntimeError::InvalidTranscriptTransition);
                }
            }
            TranscriptBodyDisposition::Retain(retained) => {
                let TranscriptCommitState::Stable(anchor) = &self.transcript_commit_state else {
                    return Err(TranscriptRuntimeError::InvalidTranscriptTransition);
                };
                if anchor.selection != resolved.target.selection
                    || anchor.cursor_row != resolved.target.cursor_row
                    || anchor.cursor_col != resolved.target.cursor_col
                    || anchor.occupied_last_row != retained.occupied_last_row
                {
                    return Err(TranscriptRuntimeError::InvalidTranscriptTransition);
                }
            }
        }

        let borrows_pending_resume = resolved.borrows_pending_resume;
        let mut target = resolved.target;
        let target_cache_start =
            transcript_store::capped_tail_start(source.bytes.as_slice(), self.store.max_transcript_bytes);
        let target_cache_bytes = &source.bytes.as_slice()[target_cache_start..];
        let target_cache = if borrows_pending_resume {
            Vec::new()
        } else {
            target_cache_bytes.to_vec()
        };
        let target_cache_origin_untrimmed = source.cache_origin_untrimmed && target_cache_start == 0;
        let mut transition_replaceable_last_line = prepared.replaceable_last_line;
        let mut transition_replaceable_start = prepared.replaceable_start;
        if transition_replaceable_last_line {
            if target_cache_bytes.is_empty() || prepared.replaceable_start >= source.bytes.len() {
                transition_replaceable_last_line = false;
                transition_replaceable_start = 0;
            } else if prepared.replaceable_start > target_cache_start {
                transition_replaceable_start = prepared.replaceable_start - target_cache_start;
            } else {
                transition_replaceable_start = 0;
            }
        }
        let target_flow = source.bytes.clone();
        let folded_summary_indices = source.folded_summary_indices.clone();
        let source_row_provenance = match target.body_disposition {
            TranscriptBodyDisposition::Paint => prepared.row_provenance.clone(),
            TranscriptBodyDisposition::Retain(_) => match &self.transcript_commit_state {
                TranscriptCommitState::Invalid => Vec::new(),
                TranscriptCommitState::Stable(anchor) => anchor.row_provenance.clone(),
                TranscriptCommitState::Recovering(receipt) => receipt.row_provenance.clone(),
            },
        };
        let append_base = self.resolve_transition_append_base(
            prepared,
            resolved.scroll_plan.prior_owned_top,
            resolved.scroll_facts,
            resolved.destructive_invalidation,
            target_flow.as_slice(),
            target.history_visual_offset,
        )?;
        let append_is_history_replay = append_base.is_some_and(|base| base.history_replay.is_some());
        let source_flow_end_exact = match &self.transcript_commit_state {
            TranscriptCommitState::Recovering(receipt) => receipt.materialized_flow_len.is_some(),
            TranscriptCommitState::Invalid | TranscriptCommitState::Stable(_) => true,
        };
        let natural_projected_flow_end = if target.projection_staged {
            target.staged_flow_end
        } else if source_flow_end_exact {
            Some(target_flow.len())
        } else {
            None
        };
        let held_projected_flow_end = if target.hold_staged {
            append_base.and_then(|base| {
                let base_visual_end = base.visual_offset.saturating_add(u32::from(base.visual_rows));
                let target_base_flow_end = transcript_painter::prepared_transcript_flow_offset_for_visual_offset(
                    prepared,
                    self.layout.cols(),
                    base_visual_end,
                )?;
                if target_base_flow_end < base.flow_len {
                    return None;
                }
                let drift = walk_text(
                    1,
                    base.cursor_col,
                    &target_flow[base.flow_len..target_base_flow_end],
                    self.layout.cols(),
                )
                .end_row
                .saturating_sub(1);
                if drift > resolved.accepted.semantic_progress_rows {
                    return Some(base.flow_len);
                }
                transcript_painter::prepared_transcript_flow_offset_for_visual_offset(
                    prepared,
                    self.layout.cols(),
                    base_visual_end
                        .saturating_add(resolved.accepted.semantic_progress_rows)
                        .saturating_sub(drift),
                )
            })
        } else {
            None
        };
        let projected_flow_end = append_base.map_or(natural_projected_flow_end, |base| {
            base.history_replay
                .map(|replay| replay.flow_end)
                .or(held_projected_flow_end)
                .or(natural_projected_flow_end)
        });
        let mut document_append = FrameDocumentAppend::default();
        let mut document_append_bytes = Vec::new();
        let mut presentation_resume_bytes = Vec::new();
        let mut presentation_pending_wrap = false;
        let mut presentation_valid = false;
        if let Some(base) = append_base
            && (!resolved.scroll_facts.recovery_rebase || append_is_history_replay)
            && !resolved.scroll_facts.recovery_projection_deferred
            && if append_is_history_replay {
                resolved.accepted.semantic_rows > 0
            } else {
                resolved.accepted.semantic_progress_rows > 0
            }
            && projected_flow_end.is_some_and(|end| end > base.flow_len)
            && resolved.scroll_plan.terminal_scroll_rows > 0
        {
            let end = projected_flow_end.unwrap_or(base.flow_len);
            let raw_append = &target_flow[base.flow_len..end];
            let resume_boundary = if base.flow_len == 0 {
                Some(transcript_painter::PresentationBoundary::default())
            } else {
                match &self.transcript_commit_state {
                    TranscriptCommitState::Recovering(receipt)
                        if receipt.presentation_valid && receipt.materialized_flow_len == Some(base.flow_len) =>
                    {
                        Some(transcript_painter::PresentationBoundary {
                            resume_bytes: receipt.presentation_resume_bytes.as_slice(),
                            cursor_col: base.cursor_col,
                            pending_wrap: receipt.presentation_pending_wrap,
                        })
                    }
                    TranscriptCommitState::Invalid
                    | TranscriptCommitState::Stable(_)
                    | TranscriptCommitState::Recovering(_) => None,
                }
            };
            let prepared_append = if borrows_pending_resume
                && base.history_replay.is_none()
                && let Some(resume_boundary) = resume_boundary
            {
                transcript_painter::prepare_resume_document_append(
                    target_flow.as_slice(),
                    self.layout.cols(),
                    base.flow_len,
                    end,
                    target.projection_staged,
                    resume_boundary,
                    true,
                )
                .map_err(TranscriptRuntimeError::from)?
            } else {
                transcript_painter::prepare_transcript_document_append(
                    target_flow.as_slice(),
                    self.layout.cols(),
                    base.flow_len,
                    end,
                    target.projection_staged,
                )
                .map_err(TranscriptRuntimeError::from)?
            };
            let append_pending_wrap = prepared_append.start_pending_wrap;
            document_append_bytes = prepared_append.bytes;
            presentation_resume_bytes = prepared_append.endpoint_resume_bytes;
            presentation_pending_wrap = prepared_append.endpoint_pending_wrap;
            presentation_valid = true;
            document_append = FrameDocumentAppend {
                bytes: if document_append_bytes.is_empty() {
                    raw_append.to_vec()
                } else {
                    document_append_bytes.clone()
                },
                start_row: base.cursor_row,
                start_col: base.cursor_col,
                start_pending_wrap: base.history_replay.is_none()
                    && base.cursor_col == self.layout.cols()
                    && append_pending_wrap,
                clear: match base.history_replay {
                    Some(replay) => FrameDocumentAppendClear::Rows(replay.clear_rows),
                    None => FrameDocumentAppendClear::Remainder,
                },
                reset_replay: false,
            };
        }
        let source_history_visual_offset = match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => 0,
            TranscriptCommitState::Stable(anchor) => anchor.history_visual_offset,
            TranscriptCommitState::Recovering(receipt) => receipt.accepted_history_visual_offset,
        };
        let planned_history = resolve_planned_history_materialization(
            source_history_visual_offset,
            target.history_visual_offset,
            target.visual_offset,
            !document_append.is_empty(),
            target.normal_buffer_recovery_pending,
        );
        target.history_visual_offset = planned_history.visual_offset;
        target.normal_buffer_recovery_pending = planned_history.normal_buffer_recovery_pending;
        let materialized = resolve_materialized_endpoint(
            &target,
            resolved.source_endpoint_cursor_row,
            resolved.source_endpoint_cursor_col,
            append_base,
            if append_is_history_replay {
                natural_projected_flow_end
            } else {
                projected_flow_end
            },
            target_flow.len(),
            resolved.target_layout.transcript_area,
        );
        let materialized_without_append = materialized_endpoint_without_append(
            &self.transcript_commit_state,
            &document_append,
            materialized,
            &self.committed_frame_layout,
        );
        Ok(TranscriptTransition {
            scroll_plan: resolved.scroll_plan,
            document_append,
            history_settle_pending: resolved.scroll_facts.recovery_rebase
                && !self.full_transcript_active()
                && self.finality_releasable_offset(prepared, resolved.scroll_facts.target_visual_offset)
                    > target.history_visual_offset,
            document_append_bytes,
            resize_reflow_rows: resolved.scroll_facts.resize_reflow_rows,
            semantic_rows: resolved.scroll_facts.semantic_rows,
            semantic_progress_rows: resolved.scroll_facts.semantic_progress_rows,
            recovery_rebase: resolved.scroll_facts.recovery_rebase,
            recovery_progress_compatible: resolved.scroll_facts.recovery_progress_compatible,
            recovery_tracks_semantic_progress: resolved.scroll_facts.recovery_tracks_semantic_progress,
            recovery_projection_deferred: resolved.scroll_facts.recovery_projection_deferred,
            body_disposition: target.body_disposition,
            target_flow,
            target_flow_owned: !borrows_pending_resume,
            presentation_resume_bytes,
            presentation_pending_wrap,
            presentation_valid,
            target_cache,
            target_cache_unchanged: borrows_pending_resume,
            target_cache_origin_untrimmed,
            folded_summary_indices,
            target_layout: resolved.target_layout,
            selection: target.selection,
            visual_offset: target.visual_offset,
            history_visual_offset: target.history_visual_offset,
            source_endpoint_visual_offset: target.source_endpoint_visual_offset,
            total_visual_rows: target.total_visual_rows,
            materialized,
            materialized_without_append,
            cursor_row: target.cursor_row,
            cursor_col: target.cursor_col,
            replaceable_last_line: transition_replaceable_last_line,
            replaceable_start: transition_replaceable_start,
            replaceable_row: prepared.cursor.replaceable_row,
            trace_transcript_frame: prepared.trace_transcript_frame,
            trace_visible_rows: prepared.trace_visible_rows,
            measured_history_origin: target.measured_history_origin,
            row_provenance: source_row_provenance,
            retention_identity: RetentionIdentity::capture(self, source),
            normal_buffer_recovery_pending: target.normal_buffer_recovery_pending,
            history_catchup_pending: target.history_catchup_pending,
            consumed: false,
        })
    }

    /// Consumes one frame scroll commit and optional transition.
    pub fn consume_frame_scroll_commit(
        &mut self,
        scroll_plan: FrameScrollPlan,
        result: FrameCommitResult,
        transition: Option<&mut TranscriptTransition>,
    ) {
        let terminal_reset_commit = result.is_committed() && self.terminal_reset_pending;
        let resize_reset_commit = terminal_reset_commit
            && (self.pending_resize_observation.is_some() || self.resize_history_row_delta.is_some());
        let scroll_commit = result.scroll_commit(scroll_plan);
        self.ack_preserved_row_release_commit(scroll_plan, scroll_commit);
        let committed_selection = if result.is_committed() {
            transition.as_ref().map(|value| value.selection)
        } else {
            None
        };
        if let Some(value) = transition {
            assert_eq!(value.scroll_plan, scroll_plan);
            self.consume_transcript_transition_with_commit(value, result, scroll_commit);
        }
        self.resize_bottom_anchor_pending = next_resize_bottom_anchor_pending(
            self.resize_bottom_anchor_pending,
            terminal_reset_commit,
            resize_reset_commit,
            committed_selection.and_then(|selection| selection.tail_kind),
            committed_selection.map_or(0, |selection| selection.last_visible_row),
            self.layout.content_bottom(),
        );
    }

    /// Consumes one sealed transcript transition.
    pub fn consume_transcript_transition(&mut self, transition: &mut TranscriptTransition, result: FrameCommitResult) {
        let scroll_commit = result.scroll_commit(transition.scroll_plan);
        self.consume_transcript_transition_with_commit(transition, result, scroll_commit);
    }

    fn sync_command_output_paint(&mut self) {
        if self.store.command.transcript_dirty {
            self.store.command.transcript_dirty = false;
            if let Some(entry_id) = self.store.command.dirty_entry_id.take() {
                self.mark_transcript_command_output_dirty_from(entry_id);
            } else {
                self.mark_transcript_command_output_dirty();
            }
            self.store.command.transcript_dirty = false;
        }
    }

    /// Updates the capped terminal cursor and returns the uncapped text walk.
    pub fn advance_cursor(&mut self, text: &[u8]) -> WalkResult {
        let walk = walk_text(
            u32::from(self.store.cursor_row),
            self.store.cursor_col,
            text,
            self.layout.cols(),
        );
        self.store.cursor_col = u16::try_from(walk.end_col).unwrap_or(u16::MAX);
        self.store.cursor_row = u16::try_from(walk.end_row).unwrap_or(u16::MAX).min(self.layout.rows());
        walk
    }

    /// Recomputes cursor geometry from the complete compact transcript.
    pub fn recompute_cursor_from_transcript(&mut self) {
        self.reset_cursor_tracking();
        if self.store.transcript.is_empty() {
            return;
        }
        let transcript = self.store.transcript.clone();
        self.advance_cursor(&transcript);
    }

    /// Resets logical cursor tracking to the terminal origin.
    pub fn reset_cursor_tracking(&mut self) {
        self.store.cursor_row = 1;
        self.store.cursor_col = 1;
    }

    /// Estimates the physical cursor row after reflowing a borrowed shadow grid.
    #[must_use]
    pub fn estimated_reflowed_cursor_row(&self, shadow_grid: &Grid, target_cols: u16) -> Option<u32> {
        if target_cols == 0 || shadow_grid.cursor_row() == 0 {
            return None;
        }
        Some(reflowed_rows(
            shadow_grid,
            1,
            shadow_grid.cursor_row(),
            target_cols,
            true,
        ))
    }

    /// Defers repaint work after the composer changes its extra row reservation.
    pub fn update_extra_input_rows(
        &mut self,
        footer_viewport: &mut FooterViewport,
        new_extra: u16,
    ) -> Result<(), TranscriptRuntimeError> {
        if new_extra == self.viewport.extra_input_rows {
            return Ok(());
        }
        self.viewport.extra_input_rows = new_extra;
        self.mark_transcript_dirty();
        footer_viewport.invalidate_after_external_clear();
        if self.layout.rows() > 0 {
            let top = if self.viewport.owned_top_row == 0 || self.viewport.owned_top_row > self.layout.rows() {
                1
            } else {
                self.viewport.owned_top_row
            };
            self.record_frame_invalidation(FrameInvalidationRange {
                reason: crate::paint_plan::FrameInvalidationReason::ExternalClear,
                top,
                bottom: self.layout.rows(),
            })?;
        }
        Ok(())
    }

    fn advance_cursor_for_unrecorded_write(&mut self, text: &[u8]) {
        self.advance_cursor(text);
    }

    fn borrows_pending_resume_source(&self, source: &TranscriptPreparationSource) -> bool {
        self.store
            .pending_resume_source
            .as_ref()
            .is_some_and(|pending| std::ptr::eq(source.bytes.as_ptr(), pending.bytes.as_ptr()))
    }

    /// Last turn whose lifecycle pins were successfully released.
    #[must_use]
    pub fn finalized_tool_turn_watermark(&self) -> TurnId {
        self.lifecycle_state
            .finalized_turn_watermark()
            .unwrap_or(TurnId::new(0))
    }

    fn finality_floor_bytes(&self, prepared: &PreparedTranscriptSurfacePaint) -> Option<usize> {
        self.transcript_release.finality_floor(
            &prepared.finality_candidates,
            self.finalized_tool_turn_watermark(),
            prepared.replaceable_last_line.then_some(prepared.replaceable_start),
        )
    }

    fn finality_releasable_offset(&self, prepared: &PreparedTranscriptSurfacePaint, target_offset: u32) -> u32 {
        let Some(floor_bytes) = self.finality_floor_bytes(prepared) else {
            return target_offset;
        };
        let floor_rows = prepared_visual_rows_for_flow_offset(prepared, floor_bytes);
        target_offset.min(floor_rows)
    }

    fn planned_transcript_rows(
        &self,
        prepared: &PreparedTranscriptSurfacePaint,
        source_visual_offset: u32,
        resize_reflow_rows: u16,
        semantic_rows: u32,
        semantic_progress_rows: u32,
    ) -> u16 {
        let semantic_cap = if self.store.pending_resume_source.is_some() {
            RESUME_PUBLICATION_ROWS_PER_FRAME
        } else {
            u32::MAX
        };
        let planned = frame_inline_scroll_budget_capped(resize_reflow_rows, semantic_rows, semantic_cap);
        if semantic_rows == 0 {
            return planned;
        }
        if let Some(projection) =
            self.materialized_transcript_projection(source_visual_offset, prepared.projection_area())
            && !projection.raw_flow_exact
        {
            return frame_inline_scroll_budget_capped(
                resize_reflow_rows,
                semantic_rows,
                projection.visual_rows.min(semantic_cap.min(u32::from(u16::MAX)) as u16) as u32,
            );
        }
        let accepted = accepted_transcript_rows_for_inline_rows(
            u32::from(planned),
            resize_reflow_rows,
            semantic_rows,
            semantic_progress_rows,
        );
        if accepted.semantic_progress_rows == 0 {
            return planned;
        }
        if accepted.semantic_rows == semantic_rows && accepted.semantic_progress_rows == semantic_progress_rows {
            return planned;
        }
        if transcript_painter::prepared_transcript_staged_flow_end_exactness(
            prepared,
            self.layout.cols(),
            prepared.projection_area(),
            source_visual_offset + accepted.semantic_progress_rows,
        )
        .unwrap_or(true)
        {
            return planned;
        }
        if let Some(projection) =
            self.materialized_transcript_projection(source_visual_offset, prepared.projection_area())
        {
            return frame_inline_scroll_budget_capped(
                resize_reflow_rows,
                semantic_rows,
                u32::from(projection.visual_rows).min(semantic_cap),
            );
        }
        planned
    }

    fn materialized_transcript_projection(
        &self,
        source_visual_offset: u32,
        area: FrameRect,
    ) -> Option<MaterializedTranscriptProjection> {
        let area_rows = if area.is_empty() { 0 } else { area.height() };
        match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => None,
            TranscriptCommitState::Stable(anchor) => {
                if committed_projection_visual_offset(anchor) != source_visual_offset {
                    return None;
                }
                Some(MaterializedTranscriptProjection {
                    raw_flow_exact: anchor.flow_materialized,
                    visual_rows: projection_visual_rows_in_area(
                        anchor.total_visual_rows,
                        committed_projection_visual_offset(anchor),
                        area,
                    ),
                })
            }
            TranscriptCommitState::Recovering(receipt) => {
                if receipt.materialized_visual_offset != source_visual_offset {
                    return None;
                }
                Some(MaterializedTranscriptProjection {
                    raw_flow_exact: receipt.materialized_flow_len.is_some(),
                    visual_rows: receipt.materialized_visual_rows.min(area_rows),
                })
            }
        }
    }

    fn plan_recovering_scroll(
        &self,
        prepared: &PreparedTranscriptSurfacePaint,
        receipt: &TranscriptRecoveryReceipt,
        target_offset: u32,
        target_total_visual_rows: u32,
    ) -> TranscriptScrollFacts {
        let source_equal = prepared.bytes == receipt.flow;
        let source_prefix_growth =
            prepared.bytes.len() > receipt.flow.len() && prepared.bytes.starts_with(receipt.flow.as_slice());
        let source_compatible = source_equal || source_prefix_growth;
        let source_visual_compatible = if source_equal {
            target_total_visual_rows == receipt.attempt_total_visual_rows
        } else if source_prefix_growth {
            target_total_visual_rows >= receipt.attempt_total_visual_rows
        } else {
            false
        };
        let resize_history_compatible = self.resize_history_row_delta.is_none()
            || (!receipt.attempt_resize_history_committed
                && self.resize_history_row_delta == receipt.attempt_resize_history_row_delta);
        let recovery_progress_compatible = source_compatible
            && source_visual_compatible
            && receipt.attempt_cols == self.layout.cols()
            && resize_history_compatible;
        let recovery_rebase = receipt.projection_rebase_pending || !recovery_progress_compatible;
        let recovery_tracks_semantic_progress = receipt.tracks_semantic_progress && source_compatible;
        let growth_rows = if recovery_progress_compatible && recovery_tracks_semantic_progress && source_prefix_growth {
            target_total_visual_rows - receipt.attempt_total_visual_rows
        } else {
            0
        };
        let resize_reflow_rows = receipt.remaining_resize_reflow_rows;
        let retained_semantic_rows = if source_compatible {
            receipt.remaining_semantic_rows
        } else {
            0
        };
        let retained_semantic_progress_rows = if recovery_progress_compatible && recovery_tracks_semantic_progress {
            receipt.remaining_semantic_progress_rows
        } else {
            0
        };
        let candidate_semantic_rows = retained_semantic_rows + growth_rows;
        let candidate_semantic_progress_rows = retained_semantic_progress_rows + growth_rows;
        let (semantic_rows, semantic_progress_rows) = if self.finality_floor_bytes(prepared).is_some() {
            let releasable_offset = self.finality_releasable_offset(prepared, target_offset);
            let bounded_growth_rows = growth_rows
                .min(releasable_offset.saturating_sub(receipt.accepted_history_visual_offset + retained_semantic_rows));
            let bounded_rows = retained_semantic_rows + bounded_growth_rows;
            let bounded_progress_growth_rows = growth_rows.min(
                releasable_offset.saturating_sub(receipt.accepted_visual_offset + retained_semantic_progress_rows),
            );
            (
                bounded_rows,
                (retained_semantic_progress_rows + bounded_progress_growth_rows).min(bounded_rows),
            )
        } else {
            (candidate_semantic_rows, candidate_semantic_progress_rows)
        };
        let acknowledged_visual_offset = receipt.accepted_visual_offset + semantic_progress_rows;
        let recovery_projection_deferred = recovery_progress_compatible
            && recovery_tracks_semantic_progress
            && transcript_painter::prepared_transcript_projection_exceeds_area(
                prepared,
                prepared.projection_area(),
                acknowledged_visual_offset,
            );
        let planned_rows = if recovery_projection_deferred {
            0
        } else {
            self.planned_transcript_rows(
                prepared,
                receipt.accepted_visual_offset,
                resize_reflow_rows,
                semantic_rows,
                semantic_progress_rows,
            )
        };
        TranscriptScrollFacts {
            source_visual_offset: receipt.accepted_visual_offset,
            target_visual_offset: target_offset,
            resize_reflow_rows,
            semantic_rows,
            semantic_progress_rows,
            planned_rows,
            source_compatible,
            recovery_rebase,
            recovery_progress_compatible,
            recovery_tracks_semantic_progress,
            recovery_projection_deferred,
            ..TranscriptScrollFacts::default()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_stable_scroll(
        &self,
        prepared: &PreparedTranscriptSurfacePaint,
        anchor: &CommittedTranscriptAnchor,
        target_offset: u32,
        target_total_visual_rows: u32,
        footer_reservation_changed: bool,
        replay_displaced_footer_history: bool,
        shadow_grid: Option<&Grid>,
    ) -> TranscriptScrollFacts {
        let source_equal = prepared.bytes == anchor.flow;
        let source_prefix_growth =
            prepared.bytes.len() > anchor.flow.len() && prepared.bytes.starts_with(anchor.flow.as_slice());
        let source_compatible = source_equal || source_prefix_growth;
        let source_visual_growth = source_prefix_growth && target_total_visual_rows > anchor.total_visual_rows;
        let width_stable = self.committed_frame_layout.terminal_cols == 0
            || self.committed_frame_layout.terminal_cols == self.layout.cols();
        let geometry_rebase = footer_reservation_changed && width_stable && self.resize_history_row_delta.is_none();
        let displaced_history_replay = if geometry_rebase && replay_displaced_footer_history {
            compatible_history_replay_range(
                prepared,
                self.layout.cols(),
                &prepared.bytes,
                &anchor.flow,
                anchor.history_visual_offset,
                target_offset,
            )
        } else {
            None
        };
        let recovery_rebase =
            (!source_compatible && !geometry_rebase) || !width_stable || self.resize_history_row_delta.is_some();
        let releasable_offset = self.finality_releasable_offset(prepared, target_offset);
        let releasable_advance = releasable_offset.saturating_sub(anchor.history_visual_offset);
        let committed_projection_offset = committed_projection_visual_offset(anchor);
        let geometry_history_rows =
            if geometry_rebase && ((source_compatible && source_visual_growth) || displaced_history_replay.is_some()) {
                target_offset.saturating_sub(anchor.history_visual_offset)
            } else {
                0
            };
        let semantic_rows = if geometry_rebase {
            geometry_history_rows
        } else if !recovery_rebase {
            if anchor.normal_buffer_recovery_pending {
                target_offset.saturating_sub(anchor.history_visual_offset)
            } else if anchor.history_catchup_pending {
                releasable_advance
            } else {
                releasable_offset.saturating_sub(anchor.visual_offset)
            }
        } else if self
            .compatible_committed_history_replay_range(prepared, anchor, &prepared.bytes, releasable_offset)
            .is_some()
        {
            releasable_advance
        } else {
            0
        };
        let finality_hold = releasable_offset < target_offset
            || (recovery_rebase
                && width_stable
                && self.committed_frame_layout.terminal_rows == self.layout.rows()
                && self.resize_history_row_delta.is_none()
                && releasable_offset > anchor.history_visual_offset.saturating_add(semantic_rows));
        let semantic_progress_rows = if source_compatible || geometry_rebase {
            semantic_rows
        } else {
            0
        };
        let resize_reflow_candidate = shadow_grid.map_or(0, |grid| {
            self.calculate_anchor_resize_reflow_scroll_rows(grid, prepared.selection)
        });
        let measured_boundary_row_pending =
            self.resize_history_row_delta.is_some() && self.full_transcript_active() && resize_reflow_candidate == 1;
        let resize_reflow_rows = if self.resize_history_row_delta.is_none() || measured_boundary_row_pending {
            resize_reflow_candidate
        } else {
            0
        };
        let planned_rows = self.planned_transcript_rows(
            prepared,
            committed_projection_offset,
            resize_reflow_rows,
            semantic_rows,
            semantic_rows,
        );
        TranscriptScrollFacts {
            source_visual_offset: committed_projection_offset,
            target_visual_offset: target_offset,
            resize_reflow_rows,
            semantic_rows,
            semantic_progress_rows,
            planned_rows,
            source_compatible,
            geometry_rebase,
            recovery_rebase,
            finality_hold,
            recovery_progress_compatible: !recovery_rebase,
            recovery_tracks_semantic_progress: source_compatible || geometry_rebase,
            ..TranscriptScrollFacts::default()
        }
    }

    fn calculate_anchor_resize_reflow_scroll_rows(&self, shadow: &Grid, next_selection: ViewportSelection) -> u16 {
        let TranscriptCommitState::Stable(anchor) = &self.transcript_commit_state else {
            return 0;
        };
        let committed = self.committed_frame_layout;
        if anchor.layout_id != committed.layout_id
            || !self.viewport.viewport_clear_pending
            || self.viewport.owned_top_row != 1
            || committed.transcript_area.top != 1
            || next_selection.top_row != 1
            || next_selection.bottom_row < next_selection.top_row
            || self.layout.cols() == 0
            || self.layout.rows() == 0
            || committed.terminal_cols == 0
            || committed.terminal_rows == 0
            || self.layout.cols() >= committed.terminal_cols
            || shadow.cols() != committed.terminal_cols
            || shadow.rows() != committed.terminal_rows
            || committed.transcript_area.is_empty()
            || shadow.cursor_row() <= committed.transcript_area.bottom
        {
            return 0;
        }
        let cursor_reflowed_row = reflowed_rows(shadow, 1, shadow.cursor_row(), self.layout.cols(), true);
        if cursor_reflowed_row <= u32::from(self.layout.rows()) {
            return 0;
        }
        let chrome_rows = reflowed_rows(
            shadow,
            committed.transcript_area.bottom.saturating_add(1),
            shadow.cursor_row(),
            self.layout.cols(),
            true,
        );
        let physical_transcript_rows = u32::from(self.layout.rows()).saturating_sub(chrome_rows);
        let target_transcript_rows = u32::from(next_selection.bottom_row - next_selection.top_row) + 1;
        physical_transcript_rows
            .saturating_sub(target_transcript_rows)
            .min(u32::from(u16::MAX)) as u16
    }

    fn resolve_transition_target(
        &self,
        source_bytes: &[u8],
        prepared: &mut PreparedTranscriptSurfacePaint,
        frame: TransitionTargetFrame,
        scroll_facts: TranscriptScrollFacts,
        accepted: AcceptedTranscriptRows,
        conditions: TranscriptTargetConditions,
    ) -> Result<TransitionTarget, TranscriptRuntimeError> {
        let target_layout = frame.layout;
        let projection_area = frame.projection_area;
        let mut target = TransitionTarget::new(prepared, scroll_facts);
        match &self.transcript_commit_state {
            TranscriptCommitState::Stable(anchor) => {
                target.history_visual_offset = target
                    .total_visual_rows
                    .min(anchor.history_visual_offset.saturating_add(accepted.semantic_rows));
                target.normal_buffer_recovery_pending = anchor.normal_buffer_recovery_pending;
                target.history_catchup_pending = anchor.history_catchup_pending;
                let plan_covers_advance = scroll_facts
                    .target_visual_offset
                    .saturating_sub(committed_projection_visual_offset(anchor))
                    <= scroll_facts.semantic_rows;
                if !scroll_facts.geometry_rebase
                    && plan_covers_advance
                    && let Some(retained) = stable_retained_transcript_body(StableRetainCandidate {
                        full_transcript_active: self.full_transcript_active(),
                        committed_layout_id: anchor.layout_id,
                        committed_flow: anchor.flow.as_slice(),
                        committed_occupied_last_row: anchor.occupied_last_row,
                        source_layout: self.committed_frame_layout,
                        source_bytes,
                        target_layout,
                        scroll_plan: frame.scroll_plan,
                        destructive_invalidation: conditions.destructive_invalidation,
                        activity_overlay_active: conditions.activity_overlay_active,
                    })
                {
                    target.retain_committed_anchor(anchor, retained);
                }
                if self.painted_stable_target_would_rewind(
                    &target,
                    anchor,
                    scroll_facts,
                    conditions.destructive_invalidation,
                ) {
                    return Err(TranscriptRuntimeError::InvalidTranscriptTransition);
                }
                if semantic_progress_needs_staging(&target, scroll_facts, accepted.semantic_progress_rows) {
                    target.stage_prepared_projection(
                        self.layout,
                        prepared,
                        projection_area,
                        scroll_facts.source_visual_offset + accepted.semantic_progress_rows,
                    )?;
                }
                if target.normal_buffer_recovery_pending
                    && scroll_facts.source_compatible
                    && target.visual_offset > target.history_visual_offset
                {
                    target.stage_prepared_history_projection(self.layout, prepared, projection_area)?;
                }
                if target.normal_buffer_recovery_pending
                    && scroll_facts.geometry_rebase
                    && target.history_visual_offset >= target.visual_offset
                {
                    target.normal_buffer_recovery_pending = false;
                }
                if !target.projection_staged
                    && matches!(target.body_disposition, TranscriptBodyDisposition::Paint)
                    && !scroll_facts.geometry_rebase
                    && !scroll_facts.recovery_rebase
                    && !self.full_transcript_active()
                    && !prepared.selection.split_active
                    && !target_layout.transcript_area.is_empty()
                    && scroll_facts
                        .target_visual_offset
                        .saturating_sub(committed_projection_visual_offset(anchor))
                        > scroll_facts.semantic_rows
                    && scroll_facts.target_visual_offset >= target.history_visual_offset
                {
                    target.stage_prepared_projection(
                        layout_for_transcript_area(self.layout, projection_area),
                        prepared,
                        projection_area,
                        scroll_facts.target_visual_offset,
                    )?;
                    target.hold_staged = true;
                }
                if let Some(history_floor) = self.stable_history_floor(&target, anchor, scroll_facts) {
                    target.stage_prepared_projection(
                        layout_for_transcript_area(self.layout, projection_area),
                        prepared,
                        projection_area,
                        history_floor,
                    )?;
                    target.source_endpoint_visual_offset = history_floor;
                }
                if scroll_facts.geometry_rebase {
                    target.history_catchup_pending = target.visual_offset > target.history_visual_offset;
                } else if target.history_visual_offset >= target.visual_offset {
                    target.history_catchup_pending = false;
                } else if scroll_facts.finality_hold {
                    target.history_catchup_pending = true;
                }
            }
            TranscriptCommitState::Recovering(receipt) => {
                target.history_visual_offset = target.total_visual_rows.min(
                    receipt
                        .accepted_history_visual_offset
                        .saturating_add(accepted.semantic_rows),
                );
                target.normal_buffer_recovery_pending = receipt.normal_buffer_recovery_pending;
                if recovering_can_advance_semantic_progress(scroll_facts) {
                    target.visual_offset = scroll_facts.source_visual_offset + accepted.semantic_progress_rows;
                    if accepted.semantic_progress_rows < scroll_facts.semantic_progress_rows {
                        target.stage_prepared_projection(
                            self.layout,
                            prepared,
                            projection_area,
                            target.visual_offset,
                        )?;
                    } else {
                        transcript_painter::reproject_prepared_transcript_for_visual_offset(
                            self.layout,
                            prepared,
                            projection_area,
                            target.visual_offset,
                        )?;
                        target.use_prepared_projection(prepared);
                    }
                }
            }
            TranscriptCommitState::Invalid => {
                if semantic_progress_needs_staging(&target, scroll_facts, accepted.semantic_progress_rows) {
                    target.stage_prepared_projection(
                        self.layout,
                        prepared,
                        projection_area,
                        accepted.semantic_progress_rows,
                    )?;
                }
            }
        }
        if target.measured_history_origin.is_none()
            && !prepared.measured_history_origin_consumed
            && scroll_facts.source_compatible
            && !conditions.destructive_invalidation
        {
            target.measured_history_origin = match &self.transcript_commit_state {
                TranscriptCommitState::Invalid => None,
                TranscriptCommitState::Stable(anchor) => anchor.measured_history_origin,
                TranscriptCommitState::Recovering(receipt) => receipt.measured_history_origin,
            };
        }
        if !scroll_facts.source_compatible {
            target.measured_history_origin = None;
        }
        Ok(target)
    }

    fn painted_stable_target_would_rewind(
        &self,
        target: &TransitionTarget,
        anchor: &CommittedTranscriptAnchor,
        scroll_facts: TranscriptScrollFacts,
        destructive_invalidation: bool,
    ) -> bool {
        let same_width = self.committed_frame_layout.terminal_cols == self.layout.cols();
        !self.full_transcript_active()
            && matches!(target.body_disposition, TranscriptBodyDisposition::Paint)
            && scroll_facts.source_compatible
            && !scroll_facts.geometry_rebase
            && same_width
            && self.resize_history_row_delta.is_none()
            && !destructive_invalidation
            && target.visual_offset > target.history_visual_offset
            && scroll_facts.target_visual_offset < anchor.visual_offset
    }

    fn stable_history_floor(
        &self,
        target: &TransitionTarget,
        anchor: &CommittedTranscriptAnchor,
        scroll_facts: TranscriptScrollFacts,
    ) -> Option<u32> {
        let stable_terminal_geometry = self.committed_frame_layout.terminal_cols == self.layout.cols()
            && self.committed_frame_layout.terminal_rows == self.layout.rows();
        if self.full_transcript_active()
            || !matches!(target.body_disposition, TranscriptBodyDisposition::Paint)
            || !stable_terminal_geometry
            || self.resize_history_row_delta.is_some()
        {
            return None;
        }
        if target.visual_offset < target.history_visual_offset {
            return Some(target.history_visual_offset);
        }
        let committed_offset = committed_projection_visual_offset(anchor);
        if !scroll_facts.source_compatible
            && target.visual_offset < committed_offset
            && target.total_visual_rows > committed_offset
        {
            return Some(committed_offset);
        }
        None
    }

    fn resolve_transition_append_base(
        &self,
        prepared: &PreparedTranscriptSurfacePaint,
        prior_owned_top: u16,
        scroll_facts: TranscriptScrollFacts,
        destructive_invalidation: bool,
        target_flow: &[u8],
        target_history_visual_offset: u32,
    ) -> Result<Option<TransitionAppendBase>, TranscriptRuntimeError> {
        match &self.transcript_commit_state {
            TranscriptCommitState::Stable(anchor) => {
                if !destructive_invalidation {
                    let replay_from_history = target_history_visual_offset > anchor.history_visual_offset
                        && (scroll_facts.geometry_rebase
                            || anchor.normal_buffer_recovery_pending
                            || anchor.history_catchup_pending);
                    if replay_from_history
                        && let Some(history_replay) = self.compatible_committed_history_replay_range(
                            prepared,
                            anchor,
                            target_flow,
                            target_history_visual_offset,
                        )
                    {
                        return Ok(Some(TransitionAppendBase {
                            flow_len: history_replay.flow_start,
                            history_replay: Some(history_replay),
                            visual_offset: anchor.history_visual_offset,
                            visual_rows: projection_visual_rows_in_area(
                                anchor.total_visual_rows,
                                anchor.history_visual_offset,
                                self.committed_frame_layout.transcript_area,
                            ),
                            cursor_row: self.committed_frame_layout.transcript_area.top,
                            cursor_col: 1,
                        }));
                    }
                    if anchor.flow_materialized
                        && self.committed_layout_matches(anchor)
                        && target_flow.len() >= anchor.flow.len()
                        && target_flow.starts_with(anchor.flow.as_slice())
                    {
                        return Ok(Some(TransitionAppendBase {
                            flow_len: anchor.flow.len(),
                            history_replay: None,
                            visual_offset: committed_projection_visual_offset(anchor),
                            visual_rows: projection_visual_rows_in_area(
                                anchor.total_visual_rows,
                                committed_projection_visual_offset(anchor),
                                self.committed_frame_layout.transcript_area,
                            ),
                            cursor_row: anchor.cursor_row,
                            cursor_col: anchor.cursor_col,
                        }));
                    }
                }
            }
            TranscriptCommitState::Recovering(receipt) => {
                if scroll_facts.recovery_progress_compatible
                    && scroll_facts.recovery_tracks_semantic_progress
                    && !scroll_facts.recovery_rebase
                    && self.committed_frame_layout.terminal_cols == self.layout.cols()
                    && self.committed_frame_layout.terminal_rows == self.layout.rows()
                    && let Some(materialized_flow_len) = receipt.materialized_flow_len
                    && recovery_append_prefix_matches(target_flow, receipt, materialized_flow_len)
                {
                    return Ok(Some(TransitionAppendBase {
                        flow_len: materialized_flow_len,
                        history_replay: None,
                        visual_offset: receipt.materialized_visual_offset,
                        visual_rows: receipt.materialized_visual_rows,
                        cursor_row: receipt.cursor_row,
                        cursor_col: receipt.cursor_col,
                    }));
                }
            }
            TranscriptCommitState::Invalid => {
                if !self.pending_resume_flow().is_empty() && !destructive_invalidation {
                    return Ok(Some(TransitionAppendBase {
                        flow_len: 0,
                        history_replay: None,
                        visual_offset: 0,
                        visual_rows: 0,
                        cursor_row: prior_owned_top,
                        cursor_col: 1,
                    }));
                }
            }
        }
        Ok(None)
    }

    fn committed_layout_matches(&self, anchor: &CommittedTranscriptAnchor) -> bool {
        anchor.layout_id == self.committed_frame_layout.layout_id
            && self.committed_frame_layout.terminal_cols == self.layout.cols()
            && self.committed_frame_layout.terminal_rows == self.layout.rows()
    }

    fn compatible_committed_history_replay_range(
        &self,
        prepared: &PreparedTranscriptSurfacePaint,
        anchor: &CommittedTranscriptAnchor,
        target_flow: &[u8],
        target_history_visual_offset: u32,
    ) -> Option<TransitionHistoryReplay> {
        if !self.committed_layout_matches(anchor) || self.resize_history_row_delta.is_some() {
            return None;
        }
        compatible_history_replay_range(
            prepared,
            self.layout.cols(),
            target_flow,
            anchor.flow.as_slice(),
            anchor.history_visual_offset,
            target_history_visual_offset,
        )
    }

    /// Applies the committed portion of a validated preserved-row release plan.
    pub fn ack_preserved_row_release(
        &mut self,
        scroll_plan: FrameScrollPlan,
        committed_terminal_scroll_rows: u16,
    ) -> Result<(), TranscriptRuntimeError> {
        scroll_plan
            .validate(self.layout.rows())
            .map_err(|_| TranscriptRuntimeError::InvalidFrameScrollPlan)?;
        self.ack_preserved_row_release_assume_valid(scroll_plan, committed_terminal_scroll_rows);
        Ok(())
    }

    /// Applies the committed portion of an already validated preserved-row release plan.
    pub fn ack_preserved_row_release_assume_valid(
        &mut self,
        scroll_plan: FrameScrollPlan,
        committed_terminal_scroll_rows: u16,
    ) {
        self.ack_preserved_row_release_commit(scroll_plan, scroll_plan.commit(committed_terminal_scroll_rows));
    }

    fn ack_preserved_row_release_commit(&mut self, scroll_plan: FrameScrollPlan, scroll_commit: FrameScrollCommit) {
        let accepted = scroll_commit.accepted_rows;
        let normalized_viewport_top =
            frame_scroll_plan::normalize_owned_top(self.viewport.viewport_top_row, self.layout.rows());
        self.viewport.owned_top_row = scroll_plan
            .prior_owned_top
            .saturating_sub(accepted.preserved_release_rows);
        self.viewport.viewport_top_row = self
            .viewport
            .owned_top_row
            .max(normalized_viewport_top.saturating_sub(accepted.preserved_release_rows));
    }

    fn consume_transcript_transition_with_commit(
        &mut self,
        transition: &mut TranscriptTransition,
        result: FrameCommitResult,
        scroll_commit: FrameScrollCommit,
    ) {
        assert!(!transition.consumed);
        let commit = resolve_transcript_transition_commit(transition, result, scroll_commit);
        if result.is_committed() {
            self.committed_frame_layout = transition.target_layout;
            self.has_committed_frame = true;
        }
        if commit.stable && transition.target_flow_owned {
            let mut previous_cache = Vec::new();
            if !transition.target_cache_unchanged {
                previous_cache = std::mem::take(&mut self.store.transcript);
                self.store.transcript = std::mem::take(&mut transition.target_cache);
                self.store.transcript_cache_origin_untrimmed = transition.target_cache_origin_untrimmed;
            }
            let stable_flow = std::mem::take(&mut transition.target_flow);
            let summary_count = self
                .store
                .command
                .folded_command_blocks
                .len()
                .min(transition.folded_summary_indices.len());
            for (block, index) in self
                .store
                .command
                .folded_command_blocks
                .iter_mut()
                .take(summary_count)
                .zip(transition.folded_summary_indices.iter())
            {
                block.summary_transcript_index = *index;
            }
            let flow_materialized = if matches!(transition.body_disposition, TranscriptBodyDisposition::Retain(_)) {
                match &self.transcript_commit_state {
                    TranscriptCommitState::Stable(anchor) => anchor.flow_materialized,
                    TranscriptCommitState::Invalid | TranscriptCommitState::Recovering(_) => false,
                }
            } else {
                true
            };
            self.transcript_commit_state = TranscriptCommitState::Stable(CommittedTranscriptAnchor {
                selection: transition.selection,
                visual_offset: transition.visual_offset,
                history_visual_offset: transition.history_visual_offset,
                total_visual_rows: transition.total_visual_rows,
                flow: stable_flow,
                flow_materialized,
                cursor_row: transition.cursor_row,
                cursor_col: transition.cursor_col,
                occupied_last_row: transition.selection.last_visible_row,
                occupied_last_row_blank: transition.selection.last_visible_row_blank,
                layout_id: transition.target_layout.layout_id,
                measured_history_origin: commit.committed_measured_history_origin,
                row_provenance: std::mem::take(&mut transition.row_provenance),
                normal_buffer_recovery_pending: transition.normal_buffer_recovery_pending,
                history_catchup_pending: transition.history_catchup_pending,
            });
            self.committed_retention_identity = std::mem::take(&mut transition.retention_identity);
            self.store.last_rendered_cols = transition.target_layout.terminal_cols;
            if self
                .store
                .pending_resume_source
                .take()
                .is_some_and(|source| !source.bytes.is_empty())
            {
                self.invalidate_transcript_anchor("resume publication retained source handoff");
                self.mark_transcript_dirty();
            }
            if !matches!(transition.body_disposition, TranscriptBodyDisposition::Retain(_))
                && !self.full_transcript_active()
            {
                self.viewport.last_visible_transcript_top_row = transition.selection.top_row;
                self.viewport.last_visible_transcript_start_line = transition.selection.start_line;
                self.viewport.last_visible_transcript_partial_skip_rows = transition.selection.partial_skip_rows;
                self.viewport.last_visible_transcript_split_active = transition.selection.split_active;
                self.viewport.last_visible_transcript_split_prefix_lines = transition.selection.split_prefix_lines;
                self.viewport.last_visible_transcript_split_suffix_start_line =
                    transition.selection.split_suffix_start_line;
                self.viewport.last_visible_transcript_last_row = transition.selection.last_visible_row;
                self.viewport.last_visible_transcript_last_row_blank = transition.selection.last_visible_row_blank;
                self.viewport.last_visible_transcript_tail_kind = transition.selection.tail_kind;
                self.viewport.last_viewport_selection = Some(transition.selection);
                self.store.cursor_row = transition.cursor_row;
                self.store.cursor_col = transition.cursor_col;
                self.store.replaceable_last_line = transition.replaceable_last_line;
                self.store.replaceable_start = transition.replaceable_start;
                self.store.replaceable_row = transition.replaceable_row;
                self.paint_trace.transcript_initialized = true;
                self.paint_trace.transcript_top = transition.selection.top_row;
                self.paint_trace.transcript_bottom = transition.selection.bottom_row;
                self.paint_trace.transcript_start_line = transition.selection.start_line;
                self.paint_trace.transcript_total_lines = transition.selection.line_count;
                self.paint_trace.transcript_visible_rows = transition.trace_visible_rows;
                self.paint_trace.transcript_partial_skip_rows = transition.selection.partial_skip_rows;
                self.paint_trace.transcript_entries = self.entries().len();
                self.paint_trace.transcript_log_frame = transition.trace_transcript_frame;
            }
            if !transition.target_flow.is_empty() && !self.has_painted_transcript {
                self.has_painted_transcript = true;
            }
            let _ = previous_cache;
        } else {
            let recovery = resolve_transcript_recovery_commit(self, transition, result, commit);
            let stable_flow = std::mem::take(&mut transition.target_flow);
            self.transcript_commit_state = TranscriptCommitState::Recovering(TranscriptRecoveryReceipt {
                accepted_visual_offset: recovery.accepted_visual_offset,
                accepted_history_visual_offset: recovery.accepted_history_visual_offset,
                attempt_visual_offset: transition.source_endpoint_visual_offset,
                attempt_total_visual_rows: transition.total_visual_rows,
                materialized_visual_offset: recovery.materialized_visual_offset,
                materialized_visual_rows: recovery.materialized_visual_rows,
                materialized_flow_len: recovery.materialized_flow_len,
                remaining_resize_reflow_rows: commit.remaining_resize_reflow_rows,
                remaining_semantic_rows: commit.remaining_semantic_rows,
                remaining_semantic_progress_rows: commit.remaining_semantic_progress_rows,
                remaining_unplanned_scroll_rows: commit.remaining_unplanned_scroll_rows,
                attempt_cols: transition.target_layout.terminal_cols,
                attempt_resize_history_row_delta: self.resize_history_row_delta,
                attempt_resize_history_committed: result.is_committed(),
                projection_rebase_pending: transition.recovery_rebase,
                tracks_semantic_progress: transition.recovery_tracks_semantic_progress,
                flow: stable_flow,
                flow_owned: transition.target_flow_owned,
                presentation_resume_bytes: std::mem::take(&mut transition.presentation_resume_bytes),
                presentation_pending_wrap: transition.presentation_pending_wrap,
                presentation_valid: transition.presentation_valid,
                cursor_row: recovery.materialized_cursor_row,
                cursor_col: recovery.materialized_cursor_col,
                document_append_committed: recovery.document_append_committed,
                measured_history_origin: commit.committed_measured_history_origin,
                row_provenance: std::mem::take(&mut transition.row_provenance),
                normal_buffer_recovery_pending: transition.normal_buffer_recovery_pending,
            });
            self.committed_retention_identity = std::mem::take(&mut transition.retention_identity);
            if commit.complete
                && !transition.recovery_projection_deferred
                && (commit.remaining_resize_reflow_rows > 0 || commit.remaining_semantic_rows > 0)
            {
                self.mark_transcript_dirty();
            }
        }
        if transition.history_settle_pending {
            self.render_requests.request(Reason::Transcript);
        }
        transition.consumed = true;
    }
}

impl TransitionTarget {
    fn new(prepared: &PreparedTranscriptSurfacePaint, scroll_facts: TranscriptScrollFacts) -> Self {
        Self {
            body_disposition: TranscriptBodyDisposition::Paint,
            selection: prepared.selection,
            visual_offset: scroll_facts.target_visual_offset,
            history_visual_offset: scroll_facts.target_visual_offset,
            source_endpoint_visual_offset: scroll_facts.target_visual_offset,
            total_visual_rows: prepared.source_total_visual_rows(),
            cursor_row: prepared.cursor.row,
            cursor_col: prepared.cursor.col,
            measured_history_origin: prepared.measured_history_origin,
            normal_buffer_recovery_pending: false,
            history_catchup_pending: false,
            staged_flow_end: None,
            projection_staged: false,
            hold_staged: false,
        }
    }

    fn retain_committed_anchor(&mut self, anchor: &CommittedTranscriptAnchor, retained: RetainedTranscriptBody) {
        self.body_disposition = TranscriptBodyDisposition::Retain(retained);
        self.selection = anchor.selection;
        self.visual_offset = anchor.visual_offset;
        self.history_visual_offset = anchor.history_visual_offset;
        self.normal_buffer_recovery_pending = anchor.normal_buffer_recovery_pending;
        self.total_visual_rows = anchor.total_visual_rows;
        self.cursor_row = anchor.cursor_row;
        self.cursor_col = anchor.cursor_col;
    }

    fn use_prepared_projection(&mut self, prepared: &PreparedTranscriptSurfacePaint) {
        self.selection = prepared.selection;
        self.cursor_row = prepared.cursor.row;
        self.cursor_col = prepared.cursor.col;
    }

    fn stage_prepared_projection(
        &mut self,
        layout: Layout,
        prepared: &mut PreparedTranscriptSurfacePaint,
        target_area: FrameRect,
        visual_offset: u32,
    ) -> Result<(), TranscriptRuntimeError> {
        self.visual_offset = visual_offset;
        if visual_offset == self.total_visual_rows {
            transcript_painter::reproject_prepared_transcript_for_visual_offset(
                layout,
                prepared,
                target_area,
                visual_offset,
            )?;
            self.staged_flow_end = transcript_painter::prepared_transcript_flow_offset_for_visual_offset(
                prepared,
                layout.cols(),
                visual_offset,
            );
        } else {
            let staged = transcript_painter::stage_prepared_transcript_for_visual_offset(
                layout,
                prepared,
                target_area,
                visual_offset,
            )?;
            self.staged_flow_end = staged.flow_end;
        }
        self.projection_staged = true;
        self.use_prepared_projection(prepared);
        Ok(())
    }

    fn stage_prepared_history_projection(
        &mut self,
        layout: Layout,
        prepared: &mut PreparedTranscriptSurfacePaint,
        target_area: FrameRect,
    ) -> Result<(), TranscriptRuntimeError> {
        let logical_visual_offset = self.visual_offset;
        self.stage_prepared_projection(layout, prepared, target_area, self.history_visual_offset)?;
        self.visual_offset = logical_visual_offset;
        self.source_endpoint_visual_offset = self.history_visual_offset;
        Ok(())
    }
}

impl TranscriptPreparationState for TranscriptRuntime {
    fn entries(&self) -> &[TranscriptEntry] {
        &self.store.command.entries
    }

    fn tool_details(&self) -> &[crate::transcript_blocks::ToolDetailRecord] {
        &self.store.command.tool_details
    }

    fn command_output_blocks(&self) -> &[command_output_runtime::CommandOutputBlock] {
        &self.store.command.command_output_blocks
    }

    fn folded_command_blocks(&self) -> &[command_output_runtime::FoldedCommandBlock] {
        &self.store.command.folded_command_blocks
    }

    fn transcript_bytes(&self) -> &[u8] {
        &self.store.transcript
    }

    fn columns(&self) -> u16 {
        self.layout.cols()
    }

    fn command_output_render_policy(&self) -> command_output_runtime::CommandOutputRenderPolicy<'_> {
        self.store.command.command_output_render
    }

    fn presentation_mode(&self) -> PresentationMode {
        self.store.presentation_mode
    }

    fn collapse_tool_calls(&self) -> bool {
        self.store.collapse_tool_calls
    }

    fn cursor_row(&self) -> u16 {
        self.store.cursor_row
    }

    fn cursor_col(&self) -> u16 {
        self.store.cursor_col
    }

    fn replaceable_row(&self) -> u16 {
        self.store.replaceable_row
    }

    fn replaceable_last_line(&self) -> bool {
        self.store.replaceable_last_line
    }

    fn replaceable_start(&self) -> usize {
        self.store.replaceable_start
    }

    fn max_transcript_bytes(&self) -> usize {
        self.store.max_transcript_bytes
    }

    fn transcript_cache_origin_untrimmed(&self) -> bool {
        self.store.transcript_cache_origin_untrimmed
    }

    fn full_transcript_active(&self) -> bool {
        TranscriptRuntime::full_transcript_active(self)
    }

    fn has_committed_frame(&self) -> bool {
        self.has_committed_frame
    }

    fn committed_retention_identity(&self) -> Option<&RetentionIdentity> {
        TranscriptRuntime::committed_retention_identity(self)
    }

    fn prepare_committed_retention_source(&self) -> Option<TranscriptPreparationSource> {
        TranscriptRuntime::prepare_committed_retention_source(self)
    }
}

impl TranscriptPublicationRebaseHost for TranscriptRuntime {
    fn entries(&self) -> &[TranscriptEntry] {
        TranscriptRuntime::entries(self)
    }

    fn assistant_tail_writable(&self) -> bool {
        self.transcript_release.assistant_tail_writable
    }

    fn retention_source_cols(&self) -> Option<u16> {
        TranscriptRuntime::retention_source_cols(self)
    }

    fn committed_retention_identity(&self) -> Option<&RetentionIdentity> {
        TranscriptRuntime::committed_retention_identity(self)
    }

    fn prepare_committed_retention_source_interruptible<F>(
        &self,
        checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Option<TranscriptPreparationSource>, BuildCheckpointError>
    where
        F: FnMut() -> bool,
    {
        TranscriptRuntime::prepare_committed_retention_source_interruptible(self, checkpoint)
    }

    fn committed_history_visual_offset(&self) -> u32 {
        TranscriptRuntime::committed_history_visual_offset(self)
    }

    fn publication_materialized_flow_len(&self) -> Option<usize> {
        match &self.transcript_commit_state {
            TranscriptCommitState::Recovering(receipt) => receipt.materialized_flow_len,
            TranscriptCommitState::Invalid | TranscriptCommitState::Stable(_) => None,
        }
    }

    fn full_transcript_active(&self) -> bool {
        TranscriptRuntime::full_transcript_active(self)
    }

    fn pending_resume_source_active(&self) -> bool {
        self.store.pending_resume_source.is_some()
    }

    fn rebase_retained_transcript(&mut self, mapping: &RetentionRebase<'_>, retained_identity: RetentionIdentity) {
        TranscriptRuntime::rebase_retained_transcript(self, mapping, retained_identity);
    }

    fn store(&self) -> &TranscriptStore {
        &self.store
    }

    fn store_mut(&mut self) -> &mut TranscriptStore {
        &mut self.store
    }
}

fn rebased_rewrite_mode(retained_prefix: bool, prefix_trims: &[RetentionPrefixTrim]) -> bool {
    retained_prefix || !prefix_trims.is_empty()
}

fn retained_history_offset(mapping: &RetentionRebase<'_>, identity: &RetentionIdentity, history: u32) -> u32 {
    let mut result = mapping.visual(history);
    if identity.publication_entries.is_empty() {
        return result;
    }
    let mut owner = None;
    for (index, line) in mapping.before_source().line_provenance.iter().enumerate() {
        owner = crate::rewrite_publication::publication_owner(owner, *line);
        if mapping.before_source().transcript_visual_row_offsets[index + 1] <= history {
            continue;
        }
        if let Some(id) = owner
            && identity.publication_entries.contains(&id)
        {
            result =
                result.min(mapping.visual(history.max(mapping.before_source().transcript_visual_row_offsets[index])));
        }
    }
    result
}

impl TranscriptPaintHost for TranscriptRuntime {
    fn layout(&self) -> Layout {
        self.layout
    }

    fn viewport_top_row(&self) -> u16 {
        self.viewport.viewport_top_row
    }

    fn set_viewport_top_row(&mut self, row: u16) {
        self.viewport.viewport_top_row = row;
    }

    fn owned_top_row(&self) -> u16 {
        self.viewport.owned_top_row
    }

    fn set_owned_top_row(&mut self, row: u16) {
        self.viewport.owned_top_row = row;
    }

    fn pending_scroll_compact(&self) -> bool {
        self.viewport.pending_scroll_compact
    }

    fn set_pending_scroll_compact(&mut self, pending: bool) {
        self.viewport.pending_scroll_compact = pending;
    }

    fn set_cursor_row(&mut self, row: u16) {
        self.store.cursor_row = row;
    }

    fn set_cursor_col(&mut self, col: u16) {
        self.store.cursor_col = col;
    }

    fn set_replaceable_row(&mut self, row: u16) {
        self.store.replaceable_row = row;
    }

    fn set_last_paint_bottom_reserved_rows(&mut self, rows: u16) {
        self.viewport.last_paint_bottom_reserved_rows = rows;
    }

    fn ensure_paint_reservation(&mut self) {
        TranscriptRuntime::ensure_paint_reservation(self);
    }

    fn begin_paint(&mut self) -> usize {
        TranscriptRuntime::begin_paint(self)
    }

    fn end_paint(&mut self, entry_len: usize) {
        TranscriptRuntime::end_paint(self, entry_len);
    }

    fn commit_prepared_viewport(&mut self, prepared: &PreparedTranscriptSurfacePaint) {
        self.viewport.last_visible_transcript_top_row = prepared.selection.top_row;
        self.viewport.last_visible_transcript_start_line = prepared.selection.start_line;
        self.viewport.last_visible_transcript_partial_skip_rows = prepared.selection.partial_skip_rows;
        self.viewport.last_visible_transcript_split_active = prepared.selection.split_active;
        self.viewport.last_visible_transcript_split_prefix_lines = prepared.selection.split_prefix_lines;
        self.viewport.last_visible_transcript_split_suffix_start_line = prepared.selection.split_suffix_start_line;
        self.viewport.last_visible_transcript_last_row = prepared.selection.last_visible_row;
        self.viewport.last_visible_transcript_last_row_blank = prepared.selection.last_visible_row_blank;
        self.viewport.last_visible_transcript_tail_kind = prepared.selection.tail_kind;
        self.viewport.last_viewport_selection = Some(prepared.selection);
    }

    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        TranscriptRuntime::record_frame_invalidation(self, range).map_err(|err| match err {
            TranscriptRuntimeError::Invalidation(error) => error,
            TranscriptRuntimeError::InvalidFrameInvalidationRange => FrameInvalidationError::TooManyFrameInvalidations,
            _ => FrameInvalidationError::TooManyFrameInvalidations,
        })
    }

    fn resize_history_row_delta(&self) -> Option<i32> {
        self.resize_history_row_delta
    }

    fn committed_frame_layout(&self) -> CommittedLayoutSnapshot {
        self.committed_frame_layout
    }

    fn measured_history_origin_for_flow(
        &self,
        flow: &[u8],
    ) -> Option<transcript_painter::MeasuredHistoryOriginProjection> {
        match &self.transcript_commit_state {
            TranscriptCommitState::Stable(anchor) if flow.starts_with(&anchor.flow) => anchor
                .measured_history_origin
                .map(|origin| transcript_painter::MeasuredHistoryOriginProjection {
                    origin,
                    current_cols: self.committed_frame_layout.terminal_cols,
                }),
            TranscriptCommitState::Recovering(receipt) if flow.starts_with(&receipt.flow) => receipt
                .measured_history_origin
                .map(|origin| transcript_painter::MeasuredHistoryOriginProjection {
                    origin,
                    current_cols: receipt.attempt_cols,
                }),
            _ => None,
        }
    }

    fn measured_resize_projection_for_flow(&self, flow: &[u8]) -> Option<MeasuredResizeProjection> {
        match &self.transcript_commit_state {
            TranscriptCommitState::Invalid => None,
            TranscriptCommitState::Stable(anchor) if flow.starts_with(&anchor.flow) => {
                Some(MeasuredResizeProjection::Stable)
            }
            TranscriptCommitState::Stable(_) => None,
            TranscriptCommitState::Recovering(receipt)
                if receipt.attempt_cols != 0 && flow.starts_with(&receipt.flow) =>
            {
                Some(MeasuredResizeProjection::Recovering {
                    accepted_visual_offset: receipt.accepted_visual_offset,
                    source_cols: receipt.attempt_cols,
                })
            }
            TranscriptCommitState::Recovering(_) => None,
        }
    }

    fn stable_transcript_projection_for_flow(
        &self,
        flow: &[u8],
    ) -> Option<transcript_painter::StableTranscriptProjection> {
        match &self.transcript_commit_state {
            TranscriptCommitState::Stable(anchor) if flow.starts_with(&anchor.flow) => {
                Some(transcript_painter::StableTranscriptProjection {
                    selection: anchor.selection,
                    visual_offset: committed_projection_visual_offset(anchor),
                    history_visual_offset: anchor.history_visual_offset,
                    occupied_last_row: anchor.occupied_last_row,
                    flow_unchanged: flow.len() == anchor.flow.len(),
                    measured_history_origin: anchor.measured_history_origin,
                })
            }
            _ => None,
        }
    }

    fn tail_viewport_request(&self) -> Option<TailViewportPolicy> {
        self.tail_viewport_request
    }

    fn set_tail_viewport_resolution(&mut self, resolution: TailOffsetResolution) {
        self.tail_viewport_resolution = Some(resolution);
    }

    fn resize_bottom_anchor_pending(&self) -> bool {
        self.resize_bottom_anchor_pending
    }

    fn attempt_has_invalidations(&self) -> bool {
        !self.frame_invalidations.is_empty()
    }

    fn paint_trace_mut(&mut self) -> Option<&mut transcript_painter::TranscriptPaintTrace> {
        Some(&mut self.paint_trace)
    }
}

impl ViewportRuntimeHost for TranscriptRuntime {
    fn viewport_runtime_state(&self) -> &ViewportRuntimeState {
        &self.viewport
    }

    fn viewport_runtime_state_mut(&mut self) -> &mut ViewportRuntimeState {
        &mut self.viewport
    }

    fn transcript_entries(&self) -> &[TranscriptEntry] {
        self.entries()
    }

    fn transcript_bytes(&self) -> &[u8] {
        &self.store.transcript
    }

    fn transcript_styles(&self) -> Styles<'_> {
        self.retained_transcript_styles()
    }

    fn invalidate_transcript_anchor(&mut self, _reason: &'static str) {
        self.transcript_commit_state = TranscriptCommitState::Invalid;
    }

    fn request_transcript_paint(&mut self) {
        self.mark_transcript_dirty();
    }

    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        TranscriptRuntime::record_frame_invalidation(self, range).map_err(|err| match err {
            TranscriptRuntimeError::Invalidation(error) => error,
            TranscriptRuntimeError::InvalidFrameInvalidationRange => FrameInvalidationError::TooManyFrameInvalidations,
            _ => FrameInvalidationError::TooManyFrameInvalidations,
        })
    }
}

#[must_use]
/// Keeps a resize bottom anchor pending until reset completion or cancellation reaches it.
pub fn next_resize_bottom_anchor_pending(
    pending: bool,
    terminal_reset_commit: bool,
    resize_reset_commit: bool,
    tail_kind: Option<TranscriptBlockKind>,
    occupied_last_row: u16,
    content_bottom_row: u16,
) -> bool {
    let next = if terminal_reset_commit {
        resize_reset_commit
    } else {
        pending
    };
    if tail_kind == Some(TranscriptBlockKind::CancelNotice) && occupied_last_row == content_bottom_row {
        return false;
    }
    next
}

fn layout_for_transcript_area(layout: Layout, area: FrameRect) -> Layout {
    Layout::from_geometry(
        layout.rows(),
        layout.cols(),
        area.bottom,
        layout.divider_top_row(),
        layout.input_row(),
        layout.divider_bottom_row(),
        layout.hint_row(),
    )
}

fn committed_projection_visual_offset(anchor: &CommittedTranscriptAnchor) -> u32 {
    if anchor.normal_buffer_recovery_pending {
        anchor.history_visual_offset
    } else {
        anchor.visual_offset
    }
}

fn recovery_append_prefix_matches(
    target_flow: &[u8],
    receipt: &TranscriptRecoveryReceipt,
    materialized_flow_len: usize,
) -> bool {
    materialized_flow_len <= receipt.flow.len()
        && materialized_flow_len <= target_flow.len()
        && target_flow[..materialized_flow_len] == receipt.flow[..materialized_flow_len]
}

fn compatible_history_replay_range(
    prepared: &PreparedTranscriptSurfacePaint,
    cols: u16,
    target_flow: &[u8],
    committed_flow: &[u8],
    source_history_visual_offset: u32,
    target_history_visual_offset: u32,
) -> Option<TransitionHistoryReplay> {
    if target_history_visual_offset <= source_history_visual_offset {
        return None;
    }
    let flow_start = transcript_painter::prepared_transcript_flow_offset_for_visual_offset(
        prepared,
        cols,
        source_history_visual_offset,
    )?;
    let flow_end = transcript_painter::prepared_transcript_flow_offset_for_visual_offset(
        prepared,
        cols,
        target_history_visual_offset,
    )?;
    if flow_end <= flow_start || flow_start > committed_flow.len() {
        return None;
    }
    let overlap_end = flow_end.min(committed_flow.len());
    if overlap_end > target_flow.len() || target_flow[..overlap_end] != committed_flow[..overlap_end] {
        return None;
    }
    let clear_rows = u16::try_from(target_history_visual_offset - source_history_visual_offset).ok()?;
    Some(TransitionHistoryReplay {
        flow_start,
        flow_end,
        clear_rows,
    })
}

fn resolve_planned_history_materialization(
    source_visual_offset: u32,
    target_visual_offset: u32,
    target_projection_offset: u32,
    document_append_planned: bool,
    recovery_pending: bool,
) -> PlannedHistoryMaterialization {
    if !recovery_pending {
        return PlannedHistoryMaterialization {
            visual_offset: target_visual_offset,
            normal_buffer_recovery_pending: false,
        };
    }
    if target_visual_offset <= source_visual_offset {
        return PlannedHistoryMaterialization {
            visual_offset: target_visual_offset,
            normal_buffer_recovery_pending: true,
        };
    }
    if document_append_planned {
        return PlannedHistoryMaterialization {
            visual_offset: target_visual_offset,
            normal_buffer_recovery_pending: target_visual_offset < target_projection_offset,
        };
    }
    PlannedHistoryMaterialization {
        visual_offset: source_visual_offset,
        normal_buffer_recovery_pending: true,
    }
}

fn frame_inline_scroll_budget(resize_reflow_rows: u16, semantic_rows: u32) -> u16 {
    frame_inline_scroll_budget_capped(resize_reflow_rows, semantic_rows, u32::MAX)
}

fn frame_inline_scroll_budget_capped(resize_reflow_rows: u16, semantic_rows: u32, semantic_cap: u32) -> u16 {
    let semantic_budget = semantic_rows
        .min(semantic_cap)
        .min(u32::from(u16::MAX.saturating_sub(resize_reflow_rows)));
    resize_reflow_rows.saturating_add(semantic_budget as u16)
}

fn projection_visual_rows_in_area(total_visual_rows: u32, visual_offset: u32, area: FrameRect) -> u16 {
    if area.is_empty() {
        return 0;
    }
    projection_visual_rows(total_visual_rows, visual_offset).min(area.height())
}

fn projection_visual_rows(total_visual_rows: u32, visual_offset: u32) -> u16 {
    total_visual_rows.saturating_sub(visual_offset).min(u32::from(u16::MAX)) as u16
}

#[cfg(test)]
fn visual_offset_for_selection(line_rows: &[u16], selection: ViewportSelection) -> u32 {
    line_rows[..selection.start_line.min(line_rows.len())]
        .iter()
        .map(|&rows| u32::from(rows))
        .sum::<u32>()
        .saturating_add(u32::from(selection.partial_skip_rows))
}

fn reflowed_rows(grid: &Grid, start_row: u16, end_row: u16, target_cols: u16, include_cursor: bool) -> u32 {
    if target_cols == 0 || start_row == 0 || start_row > end_row || start_row > grid.rows() {
        return 0;
    }
    let cursor_col = grid
        .render_snapshot()
        .map_or(1, |snapshot| snapshot.cursor().column.saturating_add(1));
    let mut total = 0_u32;
    for row in start_row..=end_row.min(grid.rows()) {
        let mut occupied_col = 0_u16;
        for col in 1..=grid.cols() {
            if let Some(cell) = grid.cell_at(row, col)
                && (cell.codepoint != ' ' || cell.combining_suffix_id != 0 || cell.style != Default::default())
            {
                occupied_col = col;
            }
        }
        if include_cursor && row == grid.cursor_row() {
            occupied_col = occupied_col.max(cursor_col);
        }
        total = total.saturating_add(if occupied_col == 0 {
            1
        } else {
            (u32::from(occupied_col) - 1) / u32::from(target_cols) + 1
        });
    }
    total
}

fn prepared_visual_rows_for_flow_offset(prepared: &PreparedTranscriptSurfacePaint, flow_offset: usize) -> u32 {
    if flow_offset == 0 {
        return 0;
    }
    if flow_offset >= prepared.bytes.len() {
        return prepared.source_total_visual_rows();
    }
    let lines = &prepared.visible_lines;
    let visual_rows = prepared.source_visual_rows();
    let mut rows = 0_u32;
    for (index, line) in lines.iter().enumerate() {
        if let PreparedVisibleLine::Transcript { line_ref } = line
            && line_ref.line_ref.start as usize >= flow_offset
        {
            return rows;
        }
        if let Some(row_count) = visual_rows.get(index) {
            rows += u32::from(*row_count);
        }
    }
    rows
}

fn accepted_transcript_rows(
    scroll_plan: FrameScrollPlan,
    committed_terminal_scroll_rows: u16,
    resize_reflow_rows: u16,
    semantic_rows: u32,
    semantic_progress_rows: u32,
) -> AcceptedTranscriptRows {
    let accepted_scroll_rows = scroll_plan.commit(committed_terminal_scroll_rows).accepted_rows;
    accepted_transcript_rows_for_inline_rows(
        accepted_scroll_rows.inline_advance_rows,
        resize_reflow_rows,
        semantic_rows,
        semantic_progress_rows,
    )
}

fn accepted_transcript_rows_for_inline_rows(
    accepted_inline_rows: u32,
    resize_reflow_rows: u16,
    semantic_rows: u32,
    semantic_progress_rows: u32,
) -> AcceptedTranscriptRows {
    let accepted_resize_reflow_rows = accepted_inline_rows.min(u32::from(resize_reflow_rows)) as u16;
    let accepted_semantic_rows = accepted_inline_rows
        .saturating_sub(u32::from(accepted_resize_reflow_rows))
        .min(semantic_rows);
    debug_assert!(semantic_progress_rows <= semantic_rows);
    let unprojected_semantic_rows = semantic_rows - semantic_progress_rows;
    let accepted_unprojected_semantic_rows = accepted_semantic_rows.min(unprojected_semantic_rows);
    AcceptedTranscriptRows {
        resize_reflow_rows: accepted_resize_reflow_rows,
        semantic_rows: accepted_semantic_rows,
        semantic_progress_rows: accepted_semantic_rows - accepted_unprojected_semantic_rows,
    }
}

fn semantic_progress_needs_staging(
    target: &TransitionTarget,
    scroll_facts: TranscriptScrollFacts,
    accepted_semantic_progress_rows: u32,
) -> bool {
    matches!(target.body_disposition, TranscriptBodyDisposition::Paint)
        && !scroll_facts.recovery_rebase
        && scroll_facts.recovery_tracks_semantic_progress
        && accepted_semantic_progress_rows < scroll_facts.semantic_progress_rows
}

fn recovering_can_advance_semantic_progress(scroll_facts: TranscriptScrollFacts) -> bool {
    scroll_facts.recovery_progress_compatible
        && scroll_facts.recovery_tracks_semantic_progress
        && !scroll_facts.recovery_projection_deferred
}

fn resolve_materialized_endpoint(
    target: &TransitionTarget,
    source_endpoint_cursor_row: u16,
    source_endpoint_cursor_col: u16,
    append_base: Option<TransitionAppendBase>,
    projected_flow_end: Option<usize>,
    target_flow_len: usize,
    transcript_area: FrameRect,
) -> MaterializedEndpoint {
    let materialized_visual_offset = if target.projection_staged && target.staged_flow_end.is_none() {
        target.visual_offset
    } else {
        target.history_visual_offset
    };
    let mut endpoint = MaterializedEndpoint {
        visual_offset: materialized_visual_offset,
        visual_rows: projection_visual_rows_in_area(
            target.total_visual_rows,
            materialized_visual_offset,
            transcript_area,
        ),
        flow_len: projected_flow_end,
        cursor_row: target.cursor_row,
        cursor_col: target.cursor_col,
    };
    let Some(base) = append_base else {
        return endpoint;
    };
    let Some(flow_end) = projected_flow_end else {
        return endpoint;
    };
    if base.flow_len < flow_end {
        return endpoint;
    }
    endpoint.flow_len = Some(base.flow_len);
    if base.flow_len == target_flow_len {
        endpoint.visual_offset = target.source_endpoint_visual_offset;
        endpoint.visual_rows = projection_visual_rows_in_area(
            target.total_visual_rows,
            target.source_endpoint_visual_offset,
            transcript_area,
        );
        endpoint.cursor_row = source_endpoint_cursor_row;
        endpoint.cursor_col = source_endpoint_cursor_col;
    } else {
        endpoint.visual_offset = base.visual_offset;
        endpoint.visual_rows = base.visual_rows;
        endpoint.cursor_row = base.cursor_row;
        endpoint.cursor_col = base.cursor_col;
    }
    endpoint
}

fn materialized_endpoint_without_append(
    commit_state: &TranscriptCommitState,
    document_append: &FrameDocumentAppend,
    planned: MaterializedEndpoint,
    committed_layout: &CommittedLayoutSnapshot,
) -> MaterializedEndpoint {
    match commit_state {
        TranscriptCommitState::Stable(anchor) => MaterializedEndpoint {
            visual_offset: committed_projection_visual_offset(anchor),
            visual_rows: projection_visual_rows_in_area(
                anchor.total_visual_rows,
                committed_projection_visual_offset(anchor),
                committed_layout.transcript_area,
            ),
            flow_len: Some(anchor.flow.len()),
            cursor_row: anchor.cursor_row,
            cursor_col: anchor.cursor_col,
        },
        TranscriptCommitState::Recovering(receipt) => MaterializedEndpoint {
            visual_offset: receipt.materialized_visual_offset,
            visual_rows: receipt.materialized_visual_rows,
            flow_len: receipt.materialized_flow_len,
            cursor_row: receipt.cursor_row,
            cursor_col: receipt.cursor_col,
        },
        TranscriptCommitState::Invalid => {
            if document_append.is_empty() {
                planned
            } else {
                MaterializedEndpoint {
                    visual_offset: 0,
                    visual_rows: 0,
                    flow_len: Some(0),
                    cursor_row: document_append.start_row,
                    cursor_col: document_append.start_col,
                }
            }
        }
    }
}

fn resolve_transcript_transition_commit(
    transition: &TranscriptTransition,
    result: FrameCommitResult,
    scroll_commit: FrameScrollCommit,
) -> TranscriptTransitionCommit {
    let accepted = accepted_transcript_rows_for_inline_rows(
        scroll_commit.accepted_rows.inline_advance_rows,
        transition.resize_reflow_rows,
        transition.semantic_rows,
        transition.semantic_progress_rows,
    );
    let remaining_resize_reflow_rows = transition
        .resize_reflow_rows
        .saturating_sub(accepted.resize_reflow_rows);
    let remaining_semantic_rows = transition.semantic_rows.saturating_sub(accepted.semantic_rows);
    let remaining_semantic_progress_rows = transition
        .semantic_progress_rows
        .saturating_sub(accepted.semantic_progress_rows);
    let remaining_unplanned_scroll_rows = scroll_commit.unplanned_terminal_scroll_rows;
    let complete = result.is_committed() && scroll_commit.complete();
    TranscriptTransitionCommit {
        accepted,
        remaining_resize_reflow_rows,
        remaining_semantic_rows,
        remaining_semantic_progress_rows,
        remaining_unplanned_scroll_rows,
        complete,
        stable: complete
            && !transition.recovery_projection_deferred
            && remaining_resize_reflow_rows == 0
            && remaining_semantic_rows == 0
            && remaining_unplanned_scroll_rows == 0,
        committed_measured_history_origin: transcript_painter::advance_measured_history_origin_for_committed_rows(
            transition.target_flow.as_slice(),
            transition.measured_history_origin,
            transition.target_layout.terminal_cols,
            accepted.resize_reflow_rows,
        ),
    }
}

fn resolve_transcript_recovery_commit(
    runtime: &TranscriptRuntime,
    transition: &TranscriptTransition,
    result: FrameCommitResult,
    commit: TranscriptTransitionCommit,
) -> TranscriptRecoveryCommit {
    let source_offset = match &runtime.transcript_commit_state {
        TranscriptCommitState::Stable(anchor) => anchor.visual_offset,
        TranscriptCommitState::Recovering(receipt) => receipt.accepted_visual_offset,
        TranscriptCommitState::Invalid => 0,
    };
    let source_history_offset = match &runtime.transcript_commit_state {
        TranscriptCommitState::Stable(anchor) => anchor.history_visual_offset,
        TranscriptCommitState::Recovering(receipt) => receipt.accepted_history_visual_offset,
        TranscriptCommitState::Invalid => 0,
    };
    let projection_base_offset = if transition.recovery_rebase && !transition.recovery_progress_compatible {
        transition.visual_offset
    } else {
        source_offset
    };
    let accepted_visual_offset = projection_base_offset.saturating_add(commit.accepted.semantic_progress_rows);
    let materialized = if commit.complete
        || result.document_append_applied()
        || !transition.recovery_progress_compatible
        || !transition.recovery_tracks_semantic_progress
        || transition.recovery_rebase
    {
        transition.materialized
    } else {
        transition.materialized_without_append
    };
    TranscriptRecoveryCommit {
        accepted_visual_offset,
        accepted_history_visual_offset: transition
            .total_visual_rows
            .min(source_history_offset.saturating_add(commit.accepted.semantic_rows)),
        materialized_visual_offset: materialized.visual_offset,
        materialized_visual_rows: materialized.visual_rows,
        materialized_flow_len: materialized.flow_len,
        materialized_cursor_row: materialized.cursor_row,
        materialized_cursor_col: materialized.cursor_col,
        document_append_committed: transition.recovery_tracks_semantic_progress
            && materialized.visual_offset > accepted_visual_offset,
    }
}

#[cfg(test)]
mod tests;
