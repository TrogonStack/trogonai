//! Rust keeps the same two-grid contract in memory: `shadow` is the frame builder's authoritative terminal and `vt` observes only bytes accepted by the frame sink.

#![cfg(test)]

use std::cell::RefCell;
use std::error::Error;
use std::fmt::Write as _;
use trogonai_harness_output::ActivityProjection;
use trogonai_harness_output::Depth as TranscriptDepth;
use trogonai_harness_render::activity_overlay::ActivityPlacement;
use trogonai_harness_render::activity_placement;
use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_render::footer_layout::FooterRows;
use trogonai_harness_render::footer_render_input::{RenderContext, activity_projection_rows};
use trogonai_harness_render::footer_surface_frame::{
    FooterFramePaintTrace, SurfaceFooterComposerInput, SurfaceFooterMeasurement, SurfaceFooterShell,
    commit_surface_footer_frame, current_surface_footer_transcript_state, measure_surface_footer,
    prepare_measured_surface_footer_frame_for_plan, resolve_candidate_frame_invalidations,
};
use trogonai_harness_render::footer_viewport::{FooterViewport, paint_footer_into_surface};
use trogonai_harness_render::frame_builder::{
    BuildFrameOptions, FrameShell, FrameShellParts, TraceCounters, TranscriptBodyDisposition, build_and_flush_frame,
};
use trogonai_harness_render::frame_fixed_point::{self, CandidatePreparation, CandidateResolution};
use trogonai_harness_render::frame_layout::{
    ActivityState, BodyMode, CommittedLayoutSnapshot, FooterMeasurement, FrameLayout, FramePlacementPolicy,
    PaintPlanOptions, PromptTurnReservation, SolveInput, Thinking,
};
use trogonai_harness_render::frame_retention::transcript_area_has_destructive_invalidation;
use trogonai_harness_render::frame_scroll_plan::{FrameDocumentAppendClear, FrameScrollPlan};
use trogonai_harness_render::frame_surface::{FrameSurface, FrameSurfaceError};
use trogonai_harness_render::frame_types::FrameRect;
use trogonai_harness_render::paint_plan::{
    ActivityPaintResult, CellOwner, FooterReservationSource, FrameBand, FrameCursorTarget, FrameInvalidationError,
    FrameInvalidationRange, FrameInvalidationSet, PaintPlan,
};
use trogonai_harness_render::render_request::Reason;
use trogonai_harness_render::shimmer_runtime::{ActivityPaintInput, ActivityPaintStyle, paint_activity_into_surface};
use trogonai_harness_render::source_preparation::TranscriptPreparationSource;
use trogonai_harness_render::terminal_diff::{FrameSink, FrameSinkWriteResult, ShadowCommitState};
use trogonai_harness_render::transcript_blocks::{
    RawEntryClass, Styles, TranscriptBlockKind, footer_boundary_gap_rows_for_tail,
};
use trogonai_harness_render::transcript_painter::{
    PreparedTranscriptSurfacePaint, TranscriptPainterError, paint_prepared_transcript_into_surface,
};
use trogonai_harness_render::transcript_runtime::{
    ResizeObservation, ResolvedTranscriptTarget, TranscriptCommitDiagnosticState, TranscriptCommitState,
    TranscriptRuntime, TranscriptRuntimeError, TranscriptScrollFacts, TranscriptTargetConditions,
    TranscriptTransitionConditions,
};
use trogonai_harness_terminal::engine::{Color, FeedStats, Grid};
use trogonai_harness_text::markdown_payload::CodeBlockPayload;
use trogonai_harness_types::{
    Layout, Metrics, NoticeTone, SemanticNotice, StartedTool, ToolActivityKind, ToolCallId, ToolLifecycleEvent,
    ToolLifecycleId, ToolName, ToolOutcome, ToolOutcomeKind, TurnId, UserTurn,
};

use crate::constants::APPROVAL_SCROLLBACK_TRANSCRIPT;
use crate::resize_runtime::{
    ResizeRuntimeError, ResizeShell, acknowledge_frame_commit, apply_resize_with_layout, pending_frame_commit,
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TestBodyDisposition {
    #[default]
    Paint,
    Retain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TestFrameObservation {
    pub(crate) shadow_state: ShadowCommitState,
    pub(crate) body_disposition: TestBodyDisposition,
    pub(crate) body_paints: usize,
    pub(crate) retained_transcript_changed_cells: usize,
    pub(crate) document_append_bytes: usize,
    pub(crate) document_append_clear_rows: Option<u16>,
    pub(crate) transcript_history_floor_respected: bool,
    pub(crate) planned_scroll_rows: u16,
    pub(crate) committed_scroll_rows: u16,
    pub(crate) unplanned_scroll_rows: u16,
    pub(crate) changed_cells: usize,
}

impl Default for TestFrameObservation {
    fn default() -> Self {
        Self {
            shadow_state: ShadowCommitState::Committed,
            body_disposition: TestBodyDisposition::Paint,
            body_paints: 0,
            retained_transcript_changed_cells: 0,
            document_append_bytes: 0,
            document_append_clear_rows: None,
            transcript_history_floor_respected: true,
            planned_scroll_rows: 0,
            committed_scroll_rows: 0,
            unplanned_scroll_rows: 0,
            changed_cells: 0,
        }
    }
}

#[derive(Debug, Default)]
struct RecordingFrameSink {
    bytes: Vec<u8>,
}

impl FrameSink for RecordingFrameSink {
    fn write_frame(&mut self, _metrics: &mut Metrics, bytes: &[u8]) -> FrameSinkWriteResult {
        self.bytes.extend_from_slice(bytes);
        FrameSinkWriteResult::Complete
    }
}

pub(crate) struct Harness {
    pub(crate) vt: Grid,
    shadow: Grid,
    sink: RecordingFrameSink,
    read_offset: usize,
    pub(crate) shell: TranscriptRuntime,
    footer_viewport: FooterViewport,
    pub(crate) metrics: Metrics,
    pub(crate) frame_redraw: bool,
    pub(crate) last_frame: TestFrameObservation,
    recorded_resizes: Vec<(u16, u16)>,
    composer_draft: String,
    composer_cursor: usize,
    footer_trace: FooterFramePaintTrace,
}

impl Harness {
    pub(crate) fn init(cols: u16, rows: u16, footer_rows: u16) -> TestResult<Self> {
        let layout = layout_for(cols, rows, footer_rows);
        let mut shell = TranscriptRuntime {
            layout,
            ..TranscriptRuntime::default()
        };
        shell.viewport.layout = layout;
        shell.init_viewport(layout.content_bottom());
        Ok(Self {
            vt: Grid::new(cols, rows)?,
            shadow: Grid::new(cols, rows)?,
            sink: RecordingFrameSink::default(),
            read_offset: 0,
            shell,
            footer_viewport: FooterViewport::default(),
            metrics: Metrics::default(),
            frame_redraw: false,
            last_frame: TestFrameObservation::default(),
            recorded_resizes: Vec::new(),
            composer_draft: String::new(),
            composer_cursor: 0,
            footer_trace: FooterFramePaintTrace::default(),
        })
    }

    fn set_composer_draft(&mut self, draft: &str) {
        self.composer_draft = draft.to_owned();
        self.composer_cursor = self.composer_draft.len();
    }

    fn default_render_context(&self) -> RenderContext<'static> {
        RenderContext {
            has_api_key: true,
            model: "rust-model",
            transcript_depth: self.shell.transcript_depth,
            ..RenderContext::default()
        }
    }

    fn composer_input(&self) -> SurfaceFooterComposerInput<'_> {
        SurfaceFooterComposerInput {
            text: &self.composer_draft,
            cursor: self.composer_cursor,
            ..SurfaceFooterComposerInput::default()
        }
    }

    fn frame_activity_state(&self, measurement: &SurfaceFooterMeasurement) -> ActivityState {
        match &measurement.activity_projection {
            ActivityProjection::None => ActivityState::None,
            ActivityProjection::ToolSlot {
                active, thinking_label, ..
            } => {
                if *active {
                    self.transient_activity_state(&measurement.activity_projection, thinking_label.is_some())
                } else {
                    ActivityState::None
                }
            }
            ActivityProjection::TurnThinking { .. } => {
                self.transient_activity_state(&measurement.activity_projection, false)
            }
        }
    }

    fn transient_activity_state(&self, projection: &ActivityProjection, tool_before_activity: bool) -> ActivityState {
        ActivityState::Thinking(Thinking {
            gap_above_activity: self.shell.transient_assistant_gap_rows(),
            activity_rows: activity_projection_rows(projection, self.shell.layout.cols()),
            footer_gap_after_activity: footer_boundary_gap_rows_for_tail(Some(TranscriptBlockKind::TurnSummary)),
            tool_before_activity,
        })
    }

    fn prepare_footer_transcript_source(
        &mut self,
        tracked_entry_id: Option<u32>,
        omitted_entry_id: Option<u32>,
    ) -> TestResult<TranscriptPreparationSource> {
        if self.shell.full_transcript_active() {
            let mut projection = self.prepare_full_transcript_source()?;
            let measurement = futures_executor::block_on(
                trogonai_harness_render::full_transcript_screen::measure_projection_interruptible::<fn() -> bool>(
                    &mut projection,
                    None,
                    None,
                    self.shell.layout.cols(),
                    None,
                ),
            )?;
            let visible_rows = measurement.total_rows.clamp(1, u32::from(u16::MAX)) as u16;
            let bytes = futures_executor::block_on(
                trogonai_harness_render::full_transcript_screen::render_projection_viewport_source(
                    &mut projection,
                    None,
                    None,
                    self.shell.layout.cols(),
                    visible_rows,
                    0,
                ),
            )?;
            Ok(self.shell.prepare_full_transcript_viewport_source(bytes))
        } else if let Some(entry_id) = omitted_entry_id {
            Ok(self.shell.prepare_transcript_source_omitting_entry(entry_id))
        } else {
            Ok(self.shell.prepare_transcript_source(tracked_entry_id))
        }
    }

    pub(crate) fn flush(&mut self) -> TestResult {
        if self.read_offset == self.sink.bytes.len() {
            return Ok(());
        }
        self.vt.feed(&self.sink.bytes[self.read_offset..])?;
        self.read_offset = self.sink.bytes.len();
        Ok(())
    }

    pub(crate) fn emitted_since(&self, offset: usize) -> &[u8] {
        &self.sink.bytes[offset..]
    }

    pub(crate) fn output_len(&self) -> usize {
        self.sink.bytes.len()
    }

    pub(crate) fn drive_resize(&mut self, cols: u16, rows: u16, footer_rows: u16, settled: bool) -> TestResult {
        let layout = layout_for(cols, rows, footer_rows);
        self.vt.resize(cols, rows)?;
        let mut metrics = std::mem::take(&mut self.metrics);
        apply_resize_with_layout(
            self,
            &mut metrics,
            layout,
            settled,
            &trogonai_harness_host::Tracer::disabled(),
        )?;
        self.metrics = metrics;
        self.render_transcript_frame_if_dirty()?;
        self.flush()
    }

    pub(crate) fn render_transcript_frame(&mut self) -> TestResult {
        self.render_transcript_frame_with_options(0)
    }

    pub(crate) fn render_transcript_frame_omitting_entry(&mut self, entry_id: u32) -> TestResult {
        let original = self.shell.store.command.entries.clone();
        self.shell.store.command.entries.retain(|entry| entry.id() != entry_id);
        let result = self.render_transcript_frame();
        self.shell.store.command.entries = original;
        result
    }

    pub(crate) fn render_transcript_frame_if_dirty(&mut self) -> TestResult {
        if !self.shell.transcript_band_dirty && !self.shell.render_requests.has_pending() {
            return Ok(());
        }
        self.render_transcript_frame()
    }

    pub(crate) fn init_startup_viewport(&mut self, requested_start_row: u16, min_body_rows: u16) {
        let reserve_rows = min_body_rows.min(self.shell.layout.content_bottom());
        let max_start_row = self
            .shell
            .layout
            .content_bottom()
            .saturating_sub(reserve_rows)
            .saturating_add(1)
            .max(1);
        self.shell.init_viewport(requested_start_row.min(max_start_row));
        self.shell.viewport.min_visible_viewport_rows = min_body_rows;
    }

    pub(crate) fn render_transcript_frame_with_bottom_reservation(&mut self, bottom_reserved_rows: u16) -> TestResult {
        self.render_transcript_frame_with_options(bottom_reserved_rows)
    }

    fn render_transcript_frame_with_options(&mut self, bottom_reserved_rows: u16) -> TestResult {
        self.shell.normalize_frame_invalidations();
        let mut source = self.shell.prepare_transcript_source(None);
        source.ensure_line_index();
        let reserved_rows = bottom_reserved_rows.min(self.shell.layout.content_bottom().saturating_sub(1));
        let footer_height = self.shell.layout.rows() - self.shell.layout.divider_top_row() + 1;
        let prepared_cell = RefCell::new(None::<PreparedTranscriptSurfacePaint>);
        let fixed_point = {
            let shell = &self.shell;
            frame_fixed_point::solve(
                SolveInput {
                    terminal: shell.layout,
                    owned_top: shell.viewport.owned_top_row,
                    footer: FooterMeasurement {
                        natural_rows: footer_height.saturating_add(reserved_rows),
                        min_rows: footer_height.saturating_add(reserved_rows),
                        max_rows: footer_height.saturating_add(reserved_rows),
                        ..FooterMeasurement::default()
                    },
                    transcript: source.preview,
                    activity: ActivityState::None,
                    prompt_turn: PromptTurnReservation::default(),
                    body_mode: BodyMode::Transcript,
                    prior: shell.committed_frame_layout,
                    placement_policy: FramePlacementPolicy::CompactUntilFull,
                },
                |candidate| {
                    let target_bottom = shell.layout.content_bottom() - reserved_rows;
                    if target_bottom < candidate.owned_top {
                        return Err(TranscriptRuntimeError::InvalidTranscriptTransition);
                    }
                    let mut prepared = shell.prepare_transcript_surface_paint_from_source_for_area(
                        &source,
                        FrameRect {
                            top: candidate.owned_top,
                            bottom: target_bottom,
                        },
                    );
                    prepared.bottom_reserved_rows = reserved_rows;
                    let planned_rows = shell.plan_transcript_scroll(&prepared).planned_rows;
                    *prepared_cell.borrow_mut() = Some(prepared);
                    Ok(CandidatePreparation {
                        inline_advance_rows: u32::from(planned_rows),
                        occupied_transcript_rows: candidate.transcript_area.height(),
                    })
                },
                |candidate, _| {
                    Ok(CandidateResolution {
                        occupied_transcript_rows: candidate.transcript_area.height(),
                    })
                },
            )
            .map_err(|error| match error {
                frame_fixed_point::FrameFixedPointError::Candidate(error) => error,
                frame_fixed_point::FrameFixedPointError::InvalidFrameScrollPlan => {
                    TranscriptRuntimeError::InvalidTranscriptTransition
                }
            })?
        };
        let mut prepared = prepared_cell
            .into_inner()
            .ok_or(TranscriptRuntimeError::InvalidTranscriptTransition)?;
        let scroll_plan = fixed_point.scroll_plan;
        let mut plan = transcript_only_plan(
            &self.shell,
            &prepared,
            fixed_point.layout.owned_top,
            self.shell.render_requests.pending_invalidations(),
        );
        let mut transition = self.shell.finalize_transcript_transition_for_frame(
            &source,
            &mut prepared,
            CommittedLayoutSnapshot::from_paint_plan(plan),
            &plan,
            scroll_plan,
            TranscriptTransitionConditions::default(),
        )?;
        plan.viewport = transition.selection;
        if let Some(cursor) = plan.cursor_target.as_mut() {
            cursor.row = transition.cursor_row;
            cursor.col = transition.cursor_col;
        }
        let transcript_body = transition.body_disposition;
        let disposition = match transcript_body {
            TranscriptBodyDisposition::Paint => TestBodyDisposition::Paint,
            TranscriptBodyDisposition::Retain(_) => TestBodyDisposition::Retain,
        };
        let document_append = transition.document_append.clone();
        let mut counters = TraceCounters::default();
        let layout = self.shell.layout;
        let mut body_painter =
            |surface: &mut FrameSurface| match paint_prepared_transcript_into_surface(layout, surface, &prepared) {
                Ok(_) => Ok(()),
                Err(TranscriptPainterError::Surface(error)) => Err(error),
                Err(TranscriptPainterError::InvalidTranscriptTransition) => {
                    unreachable!("prepared transcript paint is internally consistent")
                }
            };
        let mut options = BuildFrameOptions::new(plan, scroll_plan);
        options.transcript_body = transcript_body;
        options.document_append = document_append.clone();
        options.body_painter = Some(&mut body_painter);
        options.trace_counters = Some(&mut counters);
        let resize_commit = pending_frame_commit(self, false);
        let mut metrics = std::mem::take(&mut self.metrics);
        let result = futures_executor::block_on(build_and_flush_frame(self, &mut metrics, options))?;
        self.metrics = metrics;
        let scroll_commit = result.scroll_commit(scroll_plan);
        self.last_frame = TestFrameObservation {
            shadow_state: result.state(),
            body_disposition: disposition,
            body_paints: counters.body_paints,
            retained_transcript_changed_cells: counters.retained_transcript_changed_cells,
            document_append_bytes: document_append.bytes.len(),
            document_append_clear_rows: match document_append.clear {
                FrameDocumentAppendClear::Remainder => None,
                FrameDocumentAppendClear::Rows(rows) => Some(rows),
            },
            transcript_history_floor_respected: transition.visual_offset >= transition.history_visual_offset,
            planned_scroll_rows: scroll_plan.terminal_scroll_rows,
            committed_scroll_rows: result.terminal_scroll_rows_committed,
            unplanned_scroll_rows: scroll_commit.unplanned_terminal_scroll_rows,
            changed_cells: result.changed_cells,
        };
        self.shell
            .consume_frame_scroll_commit(scroll_plan, result, Some(&mut transition));
        if result.is_committed() {
            self.shell.has_committed_frame = true;
            self.shell.terminal_reset_pending = false;
            acknowledge_frame_commit(self, resize_commit, &trogonai_harness_host::Tracer::disabled());
            self.shell.transcript_band_dirty = false;
            self.footer_viewport.clear_external_invalidation();
            clear_committed_render_work(&mut self.shell.render_requests);
        }
        Ok(())
    }

    pub(crate) fn render_footer_frame(&mut self) -> TestResult {
        if !self.shell.render_requests.has_pending() {
            self.shell.render_requests.request(Reason::Footer);
        }
        if self.shell.transcript_band_dirty {
            self.shell.render_requests.request(Reason::Transcript);
        }
        if self.shell.render_requests.blocks_frame_commit() {
            return Ok(());
        }
        let mut force_redraw = self.frame_redraw;
        self.shell.normalize_frame_invalidations();
        let invalidations = self.shell.render_requests.pending_invalidations();
        let ctx = self.default_render_context();
        let composer = self.composer_input();
        let measurement = measure_surface_footer(&self.shell, None, &ctx, composer)
            .map_err(|error| format!("measure footer: {error}"))?;
        let mut footer_trace = std::mem::take(&mut self.footer_trace);
        let (footer_reservation_changed, replay_displaced_footer_history) = {
            let surface_shell = SurfaceFooterShell {
                runtime: &mut self.shell,
                footer_viewport: &mut self.footer_viewport,
                footer_trace: &mut footer_trace,
            };
            (
                measurement.changes_footer_reservation(&surface_shell),
                measurement.replays_displaced_transcript_history(&surface_shell),
            )
        };
        let activity = self.frame_activity_state(&measurement);
        let (tracked_entry_id, omitted_entry_id) = match &measurement.activity_projection {
            ActivityProjection::ToolSlot {
                entry, thinking_label, ..
            } => (Some(entry.get()), thinking_label.as_ref().map(|_| entry.get())),
            ActivityProjection::None | ActivityProjection::TurnThinking { .. } => (None, None),
        };
        let mut source = self.prepare_footer_transcript_source(tracked_entry_id, omitted_entry_id)?;
        source.ensure_line_index();
        let source_preview = source.preview;
        let prepared_cell = RefCell::new(None::<PreparedTranscriptSurfacePaint>);
        let scroll_facts_cell = RefCell::new(None::<TranscriptScrollFacts>);
        let resolved_target_cell = RefCell::new(None::<ResolvedTranscriptTarget>);
        let solve_input = SolveInput {
            terminal: self.shell.layout,
            owned_top: self.shell.viewport.owned_top_row,
            footer: measurement.frame_layout_measurement(),
            transcript: source_preview,
            activity,
            prompt_turn: PromptTurnReservation::default(),
            body_mode: BodyMode::Transcript,
            prior: self.shell.committed_frame_layout,
            placement_policy: FramePlacementPolicy::CompactUntilFull,
        };
        let solve_context = RefCell::new(FooterSolveContext {
            shell: &mut self.shell,
            footer_viewport: &mut self.footer_viewport,
            source: &source,
            measurement: &measurement,
            activity,
            footer_reservation_changed,
            replay_displaced_footer_history,
            attempt_invalidations: invalidations,
            prepared_cell: &prepared_cell,
            scroll_facts_cell: &scroll_facts_cell,
            resolved_target_cell: &resolved_target_cell,
        });
        let fixed_point = match frame_fixed_point::solve(
            solve_input,
            |candidate| solve_context.borrow_mut().prepare_candidate(candidate),
            |candidate, scroll_plan| solve_context.borrow_mut().resolve_candidate(candidate, scroll_plan),
        ) {
            Ok(fixed_point) => fixed_point,
            Err(frame_fixed_point::FrameFixedPointError::Candidate(error)) => {
                return Err(format!("footer solve: {error}").into());
            }
            Err(frame_fixed_point::FrameFixedPointError::InvalidFrameScrollPlan) => {
                return Err("footer solve: invalid frame scroll plan".into());
            }
        };
        let footer_rows = measurement.frame_layout_rows(self.shell.layout.rows(), fixed_point.layout.footer_area.top);
        let activity_placement =
            activity_placement::resolve(&measurement.activity_projection, activity, fixed_point.layout);
        let activity_hides_cursor = matches!(activity_placement, ActivityPlacement::TransientRow { .. });
        let prepared_paint = prepared_cell.into_inner();
        let resolved = resolved_target_cell.into_inner();
        let viewport = if let Some(resolved) = &resolved {
            resolved.selection()
        } else if let Some(paint) = &prepared_paint {
            paint.selection
        } else {
            current_surface_footer_transcript_state(&self.shell).selection
        };
        let cursor_target = if let Some(resolved) = &resolved {
            FrameCursorTarget {
                row: resolved.cursor_row(),
                col: resolved.cursor_col(),
                visible: !activity_hides_cursor,
            }
        } else if let Some(paint) = &prepared_paint {
            FrameCursorTarget {
                row: paint.cursor.row,
                col: paint.cursor.col,
                visible: !activity_hides_cursor,
            }
        } else {
            FrameCursorTarget {
                row: footer_rows.input_base,
                col: 1,
                visible: !activity_hides_cursor,
            }
        };
        let plan = fixed_point.layout.to_paint_plan(PaintPlanOptions {
            footer_rows,
            viewport,
            activity: activity_placement,
            invalidation: invalidations,
            synchronized_update: true,
            cursor_target: Some(cursor_target),
            preserve_scrollback: !self.shell.viewport.pending_scroll_compact,
            reset_terminal: self.shell.terminal_reset_pending,
        });
        let mut footer_frame = {
            let mut surface_shell = SurfaceFooterShell {
                runtime: &mut self.shell,
                footer_viewport: &mut self.footer_viewport,
                footer_trace: &mut footer_trace,
            };
            prepare_measured_surface_footer_frame_for_plan(
                &mut surface_shell,
                &mut force_redraw,
                None,
                &ctx,
                &measurement,
                plan,
                invalidations,
            )
            .map_err(|error| format!("prepare footer frame: {error}"))?
        };
        let mut transition = if let Some(mut prepared) = prepared_paint.clone() {
            Some(
                self.shell
                    .finalize_transcript_transition_for_frame(
                        &source,
                        &mut prepared,
                        CommittedLayoutSnapshot::from_paint_plan(footer_frame.paint),
                        &footer_frame.paint,
                        fixed_point.scroll_plan,
                        TranscriptTransitionConditions {
                            footer_reservation_changed,
                            replay_displaced_footer_history,
                        },
                    )
                    .map_err(|error| format!("finalize transition: {error}"))?,
            )
        } else {
            None
        };
        let document_append = transition
            .as_ref()
            .map(|value| value.document_append.clone())
            .unwrap_or_default();
        let transcript_body = transition
            .as_ref()
            .map(|value| value.body_disposition)
            .unwrap_or(TranscriptBodyDisposition::Paint);
        let body_disposition = match transcript_body {
            TranscriptBodyDisposition::Paint => TestBodyDisposition::Paint,
            TranscriptBodyDisposition::Retain(_) => TestBodyDisposition::Retain,
        };
        let resize_commit = pending_frame_commit(self, false);
        let scroll_plan = fixed_point.scroll_plan;
        let mut counters = TraceCounters::default();
        let mut activity_result = ActivityPaintResult {
            painted: false,
            row: 0,
            overlay: false,
        };
        let prepared_for_body = prepared_paint.clone();
        let composed_footer = footer_frame.composed.clone();
        let frame_layout = self.shell.layout;
        let footer_labels = (
            footer_frame.label().to_owned(),
            footer_frame
                .tool_label()
                .map(|label| String::from_utf8_lossy(label).into_owned()),
            footer_frame.shimmer_pos,
            footer_frame.thinking_blink,
        );
        let activity_label = std::str::from_utf8(&footer_labels.0).map_err(|_| FrameSurfaceError::OutOfMemory)?;
        let mut body_painter = |surface: &mut FrameSurface| -> Result<(), FrameSurfaceError> {
            if surface.plan.transcript_band.is_empty() {
                return Ok(());
            }
            let prepared = prepared_for_body.as_ref().ok_or(FrameSurfaceError::OwnerConflict)?;
            paint_prepared_transcript_into_surface(frame_layout, surface, prepared)
                .map(|_| ())
                .map_err(|error| match error {
                    TranscriptPainterError::Surface(error) => error,
                    TranscriptPainterError::InvalidTranscriptTransition => FrameSurfaceError::OwnerConflict,
                })
        };
        let mut footer_painter = |surface: &mut FrameSurface| -> Result<(), FrameSurfaceError> {
            paint_footer_into_surface(surface, &composed_footer).map(|_| ())
        };
        let mut activity_painter = |surface: &mut FrameSurface| -> Result<(), FrameSurfaceError> {
            activity_result = paint_activity_into_surface(
                surface,
                ActivityPaintInput {
                    label: activity_label,
                    tool_label: footer_labels.1.as_deref(),
                    shimmer_pos: footer_labels.2,
                    style: ActivityPaintStyle::Thinking,
                    thinking_blink: footer_labels.3,
                },
                &RenderTheme::default(),
                None,
            )
            .map_err(|_| FrameSurfaceError::OutOfMemory)?;
            Ok(())
        };
        let mut options = BuildFrameOptions::new(footer_frame.paint, scroll_plan);
        options.transcript_body = transcript_body;
        options.document_append = document_append.clone();
        options.body_painter = Some(&mut body_painter);
        options.footer_painter = Some(&mut footer_painter);
        options.activity_painter = Some(&mut activity_painter);
        options.trace_counters = Some(&mut counters);
        let mut metrics = std::mem::take(&mut self.metrics);
        let result = futures_executor::block_on(build_and_flush_frame(self, &mut metrics, options))?;
        self.metrics = metrics;
        let scroll_commit = result.scroll_commit(scroll_plan);
        self.last_frame = TestFrameObservation {
            shadow_state: result.state(),
            body_disposition,
            body_paints: counters.body_paints,
            retained_transcript_changed_cells: counters.retained_transcript_changed_cells,
            document_append_bytes: document_append.bytes.len(),
            document_append_clear_rows: match document_append.clear {
                FrameDocumentAppendClear::Remainder => None,
                FrameDocumentAppendClear::Rows(rows) => Some(rows),
            },
            transcript_history_floor_respected: transition
                .as_ref()
                .map(|value| value.visual_offset >= value.history_visual_offset)
                .unwrap_or(true),
            planned_scroll_rows: scroll_plan.terminal_scroll_rows,
            committed_scroll_rows: result.terminal_scroll_rows_committed,
            unplanned_scroll_rows: scroll_commit.unplanned_terminal_scroll_rows,
            changed_cells: result.changed_cells,
        };
        self.shell
            .consume_frame_scroll_commit(scroll_plan, result, transition.as_mut());
        if result.is_committed() {
            if transition.is_none() {
                self.shell.committed_frame_layout = CommittedLayoutSnapshot::from_paint_plan(footer_frame.paint);
                self.shell.invalidate_transcript_anchor("empty_test_frame_transcript");
            }
            {
                let mut surface_shell = SurfaceFooterShell {
                    runtime: &mut self.shell,
                    footer_viewport: &mut self.footer_viewport,
                    footer_trace: &mut footer_trace,
                };
                commit_surface_footer_frame(&mut surface_shell, &mut footer_frame, Some(&measurement));
            }
            self.shell.shimmer_active = activity_result.painted;
            self.shell.paint_trace.shimmer_row = if activity_result.painted {
                Some(activity_result.row)
            } else {
                None
            };
            self.shell.shimmer_is_overlay = activity_result.overlay;
            if activity_result.overlay {
                self.shell
                    .invalidate_transcript_anchor("test_transcript_activity_overlay_commit");
            }
            self.shell.has_committed_frame = true;
            self.shell.terminal_reset_pending = false;
            acknowledge_frame_commit(self, resize_commit, &trogonai_harness_host::Tracer::disabled());
            self.shell.transcript_band_dirty = false;
            self.footer_viewport.clear_external_invalidation();
            clear_committed_render_work(&mut self.shell.render_requests);
            self.frame_redraw = false;
        }
        self.footer_trace = footer_trace;
        Ok(())
    }

    fn prepare_full_transcript_source(
        &self,
    ) -> Result<
        trogonai_harness_render::full_transcript_screen::Projection,
        trogonai_harness_render::transcript_runtime::TranscriptRuntimeError,
    > {
        self.shell.build_full_transcript_projection(None)
    }
}

impl FrameShell for Harness {
    fn frame_parts(&mut self) -> Option<FrameShellParts<'_>> {
        Some(FrameShellParts {
            shadow: &mut self.shadow,
            sink: &mut self.sink,
        })
    }

    fn committed_frame_layout(&self) -> CommittedLayoutSnapshot {
        self.shell.committed_frame_layout
    }

    fn history_reset_uses_ris(&self) -> bool {
        self.shell.history_reset_uses_ris
    }

    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        self.shell.frame_invalidations.append(range)
    }
}

impl ResizeShell for Harness {
    fn layout(&self) -> Layout {
        self.shell.layout
    }
    fn set_layout(&mut self, layout: Layout) {
        self.shell.layout = layout;
        self.shell.viewport.layout = layout;
        self.shell.store.command.columns = layout.cols();
    }
    fn owned_top_row(&self) -> u16 {
        self.shell.viewport.owned_top_row
    }
    fn set_owned_top_row(&mut self, row: u16) {
        self.shell.viewport.owned_top_row = row;
    }
    fn viewport_top_row(&self) -> u16 {
        self.shell.viewport.viewport_top_row
    }
    fn set_viewport_top_row(&mut self, row: u16) {
        self.shell.viewport.viewport_top_row = row;
    }
    fn cursor_row(&self) -> u16 {
        self.shell.viewport.cursor_row
    }
    fn set_cursor_row(&mut self, row: u16) {
        self.shell.viewport.cursor_row = row;
    }
    fn cursor_col(&self) -> u16 {
        self.shell.viewport.cursor_col
    }
    fn set_cursor_col(&mut self, col: u16) {
        self.shell.viewport.cursor_col = col;
    }
    fn pending_scroll_compact(&self) -> bool {
        self.shell.viewport.pending_scroll_compact
    }
    fn set_pending_scroll_compact(&mut self, pending: bool) {
        self.shell.viewport.pending_scroll_compact = pending;
    }
    fn invalidate_transcript_anchor(&mut self, reason: &'static str) {
        self.shell.invalidate_transcript_anchor(reason);
    }
    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        self.shell.frame_invalidations.append(range)
    }
    fn has_committed_frame(&self) -> bool {
        self.shell.has_committed_frame
    }
    fn terminal_dimensions_invalid(&self) -> bool {
        self.shell.terminal_dimensions_invalid
    }
    fn set_terminal_dimensions_invalid(&mut self, invalid: bool) {
        self.shell.terminal_dimensions_invalid = invalid;
    }
    fn terminal_reset_pending(&self) -> bool {
        self.shell.terminal_reset_pending
    }
    fn set_terminal_reset_pending(&mut self, pending: bool) {
        self.shell.terminal_reset_pending = pending;
    }
    fn resize_history_row_delta(&self) -> Option<i32> {
        self.shell.resize_history_row_delta
    }
    fn set_resize_history_row_delta(&mut self, delta: Option<i32>) {
        self.shell.resize_history_row_delta = delta;
    }
    fn pending_resize_observation(&self) -> Option<ResizeObservation> {
        self.shell.pending_resize_observation
    }
    fn set_pending_resize_observation(&mut self, observation: Option<ResizeObservation>) {
        self.shell.pending_resize_observation = observation;
    }
    fn pending_resize_observation_mut(&mut self) -> Option<&mut ResizeObservation> {
        self.shell.pending_resize_observation.as_mut()
    }
    fn render_requests(&self) -> &trogonai_harness_render::render_request::RenderRequestState {
        &self.shell.render_requests
    }
    fn render_requests_mut(&mut self) -> &mut trogonai_harness_render::render_request::RenderRequestState {
        &mut self.shell.render_requests
    }
    fn footer_viewport(&mut self) -> &mut FooterViewport {
        &mut self.footer_viewport
    }
    fn viewport_clear_pending(&self) -> bool {
        self.shell.viewport.viewport_clear_pending
    }
    fn set_viewport_clear_pending(&mut self, pending: bool) {
        self.shell.viewport.viewport_clear_pending = pending;
    }
    fn min_visible_viewport_rows(&self) -> u16 {
        self.shell.viewport.min_visible_viewport_rows
    }
    fn mark_transcript_dirty(&mut self) {
        self.shell.mark_transcript_dirty();
    }
    fn record_resize(&mut self, cols: u16, rows: u16) {
        self.recorded_resizes.push((cols, rows));
    }
    fn request_terminal_reset_after_resize(
        &mut self,
        history_row_delta: Option<i32>,
    ) -> Result<(), ResizeRuntimeError> {
        let min_rows = self.shell.viewport.min_visible_viewport_rows;
        self.shell.terminal_reset_pending = true;
        self.shell.init_viewport(1);
        self.shell.reserve_visible_viewport_rows(min_rows);
        self.shell.resize_history_row_delta = history_row_delta;
        Ok(())
    }
}

struct FooterSolveContext<'a> {
    shell: &'a mut TranscriptRuntime,
    footer_viewport: &'a mut FooterViewport,
    source: &'a TranscriptPreparationSource,
    measurement: &'a SurfaceFooterMeasurement,
    activity: ActivityState,
    footer_reservation_changed: bool,
    replay_displaced_footer_history: bool,
    attempt_invalidations: FrameInvalidationSet,
    prepared_cell: &'a RefCell<Option<PreparedTranscriptSurfacePaint>>,
    scroll_facts_cell: &'a RefCell<Option<TranscriptScrollFacts>>,
    resolved_target_cell: &'a RefCell<Option<ResolvedTranscriptTarget>>,
}

impl FooterSolveContext<'_> {
    fn prepare_candidate(&mut self, candidate: FrameLayout) -> Result<CandidatePreparation, TranscriptRuntimeError> {
        self.prepared_cell.borrow_mut().take();
        *self.resolved_target_cell.borrow_mut() = None;
        *self.scroll_facts_cell.borrow_mut() = None;
        let mut inline_advance_rows = 0_u32;
        let mut occupied_transcript_rows = candidate.transcript_area.height();
        if !candidate.transcript_area.is_empty() {
            let mut paint = self.shell.prepare_transcript_surface_paint_from_source_for_frame(
                self.source,
                candidate.transcript_area,
                self.footer_reservation_changed,
            );
            let facts = self.shell.prepare_transcript_scroll_facts_for_frame(
                self.source,
                &mut paint,
                self.footer_reservation_changed,
                self.replay_displaced_footer_history,
            )?;
            inline_advance_rows = u32::from(facts.planned_rows);
            if paint.selection.last_visible_row >= candidate.transcript_area.top {
                occupied_transcript_rows = paint.selection.last_visible_row - candidate.transcript_area.top + 1;
            } else {
                occupied_transcript_rows = 0;
            }
            *self.scroll_facts_cell.borrow_mut() = Some(facts);
            *self.prepared_cell.borrow_mut() = Some(paint);
        }
        Ok(CandidatePreparation {
            inline_advance_rows,
            occupied_transcript_rows,
        })
    }

    fn resolve_candidate(
        &mut self,
        candidate: FrameLayout,
        scroll_plan: FrameScrollPlan,
    ) -> Result<CandidateResolution, TranscriptRuntimeError> {
        if candidate.transcript_area.is_empty() {
            return Ok(CandidateResolution {
                occupied_transcript_rows: 0,
            });
        }
        let mut prepared_paint = self
            .prepared_cell
            .borrow_mut()
            .take()
            .ok_or(TranscriptRuntimeError::InvalidTranscriptTransition)?;
        let scroll_facts =
            (*self.scroll_facts_cell.borrow()).ok_or(TranscriptRuntimeError::InvalidTranscriptTransition)?;
        let activity_placement =
            activity_placement::resolve(&self.measurement.activity_projection, self.activity, candidate);
        let footer_rows = self
            .measurement
            .frame_layout_rows(self.shell.layout.rows(), candidate.footer_area.top);
        let mut candidate_plan = candidate.to_paint_plan(PaintPlanOptions {
            footer_rows,
            viewport: prepared_paint.selection,
            activity: activity_placement,
            invalidation: FrameInvalidationSet::empty(),
            synchronized_update: true,
            cursor_target: Some(FrameCursorTarget {
                row: prepared_paint.cursor.row,
                col: prepared_paint.cursor.col,
                visible: true,
            }),
            preserve_scrollback: !self.shell.viewport.pending_scroll_compact,
            reset_terminal: self.shell.terminal_reset_pending,
        });
        let mut footer_trace = FooterFramePaintTrace::default();
        let surface_shell = SurfaceFooterShell {
            runtime: self.shell,
            footer_viewport: self.footer_viewport,
            footer_trace: &mut footer_trace,
        };
        candidate_plan.invalidation = resolve_candidate_frame_invalidations(
            &surface_shell,
            candidate_plan,
            Some(self.measurement.frame_invalidation_update()),
            self.attempt_invalidations,
        )
        .map_err(|_| TranscriptRuntimeError::InvalidFrameInvalidationRange)?;
        let destructive_invalidation = transcript_area_has_destructive_invalidation(
            self.shell.committed_frame_layout.transcript_area,
            candidate_plan.invalidation,
        );
        let resolved = self.shell.resolve_transcript_transition_target_for_frame(
            self.source,
            &mut prepared_paint,
            CommittedLayoutSnapshot::from_layout(candidate),
            scroll_plan,
            scroll_facts,
            TranscriptTargetConditions {
                destructive_invalidation,
                activity_overlay_active: matches!(activity_placement, ActivityPlacement::OverlayEntry(_)),
            },
        )?;
        let occupied_transcript_rows = resolved.occupied_transcript_rows();
        *self.resolved_target_cell.borrow_mut() = Some(resolved);
        *self.prepared_cell.borrow_mut() = Some(prepared_paint);
        Ok(CandidateResolution {
            occupied_transcript_rows,
        })
    }
}

fn clear_committed_render_work(state: &mut trogonai_harness_render::render_request::RenderRequestState) {
    for reason in [
        Reason::FirstFrame,
        Reason::Transcript,
        Reason::Footer,
        Reason::Modal,
        Reason::SubagentPanel,
        Reason::Animation,
        Reason::Notification,
        Reason::Resize,
        Reason::ExternalDamage,
    ] {
        state.clear_reason(reason);
    }
    state.clear_pending_invalidations();
}

fn transcript_only_plan(
    shell: &TranscriptRuntime,
    prepared: &PreparedTranscriptSurfacePaint,
    target_owned_top: u16,
    invalidation: FrameInvalidationSet,
) -> PaintPlan {
    let selection = prepared.selection;
    let preserved_band = if target_owned_top > 1 {
        FrameBand {
            top: 1,
            bottom: target_owned_top - 1,
            owner: CellOwner::PreservedShell,
        }
    } else {
        FrameBand::empty(CellOwner::PreservedShell)
    };
    let blank_band = if selection.top_row > target_owned_top {
        FrameBand {
            top: target_owned_top,
            bottom: selection.top_row - 1,
            owner: CellOwner::Gap,
        }
    } else {
        FrameBand::empty(CellOwner::Gap)
    };
    let footer_gap_band = if selection.bottom_row + 1 < shell.layout.divider_top_row() {
        FrameBand {
            top: selection.bottom_row + 1,
            bottom: shell.layout.divider_top_row() - 1,
            owner: CellOwner::Gap,
        }
    } else {
        FrameBand::empty(CellOwner::Gap)
    };
    PaintPlan {
        layout: shell.layout,
        viewport: selection,
        footer: footer_rows_for_layout(shell.layout),
        activity: ActivityPlacement::None,
        preserved_band,
        transcript_band: FrameBand {
            top: selection.top_row,
            bottom: selection.bottom_row,
            owner: CellOwner::Transcript,
        },
        blank_band,
        activity_band: FrameBand::empty(CellOwner::Activity),
        footer_gap_band,
        footer_band: FrameBand {
            top: shell.layout.divider_top_row(),
            bottom: shell.layout.rows(),
            owner: CellOwner::Footer,
        },
        invalidation,
        footer_clean_allowed: invalidation.is_empty(),
        synchronized_update: true,
        cursor_target: Some(FrameCursorTarget {
            row: prepared.cursor.row,
            col: prepared.cursor.col,
            visible: true,
        }),
        footer_reservation_source: FooterReservationSource::None,
        bottom_reserved_rows: prepared.bottom_reserved_rows,
        preserve_scrollback: !shell.viewport.pending_scroll_compact,
        reset_terminal: shell.terminal_reset_pending,
    }
}

pub(crate) fn test_reconstructive_full_transcript_replay() -> TestResult {
    let mut harness = Harness::init(80, 24, 4)?;
    harness.shell.init_viewport(1);
    let transcript = (0..60)
        .map(|index| format!("REPLAY-MARKER-{index:03} stretches beyond the terminal viewport\n"))
        .collect::<String>();
    harness.shell.append_raw_transcript_entry(transcript.as_bytes());
    harness.render_transcript_frame()?;
    harness.flush()?;
    let source = harness.shell.prepare_transcript_source(None);
    let first_source = source
        .bytes
        .windows(b"REPLAY-MARKER-000".len())
        .position(|bytes| bytes == b"REPLAY-MARKER-000")
        .expect("source includes first marker");
    let middle_source = source
        .bytes
        .windows(b"REPLAY-MARKER-030".len())
        .position(|bytes| bytes == b"REPLAY-MARKER-030")
        .expect("source includes middle marker");
    let last_source = source
        .bytes
        .windows(b"REPLAY-MARKER-059".len())
        .position(|bytes| bytes == b"REPLAY-MARKER-059")
        .expect("source includes final marker");
    assert!(first_source < middle_source && middle_source < last_source);

    let before = harness.output_len();
    harness.drive_resize(40, 24, 4, true)?;
    let emitted = harness.emitted_since(before);
    let reset = emitted
        .windows(4)
        .position(|bytes| bytes == b"\x1b[3J")
        .expect("settled replay resets scrollback");
    let last = emitted
        .windows(b"REPLAY-MARKER-059".len())
        .position(|bytes| bytes == b"REPLAY-MARKER-059")
        .expect("replay includes final marker");
    assert!(reset < last);
    assert_eq!(
        emitted
            .windows(b"REPLAY-MARKER-059".len())
            .filter(|bytes| *bytes == b"REPLAY-MARKER-059")
            .count(),
        1
    );
    Ok(())
}

/// A terminal geometry sized for tests, with `footer_rows` reserved at the
/// bottom.
#[track_caller]
pub(crate) fn layout_for(cols: u16, rows: u16, footer_rows: u16) -> Layout {
    assert!(rows > footer_rows, "rows must exceed the reserved footer rows");
    Layout::from_size(rows, cols, footer_rows).expect("a layout_for geometry is always valid")
}

/// The footer's row positions for a plain, non-active footer at `layout`.
pub(crate) fn footer_rows_for_layout(layout: Layout) -> FooterRows {
    FooterRows {
        top: layout.divider_top_row(),
        top_divider: layout.divider_top_row(),
        banner: layout.divider_top_row(),
        banner_active: false,
        banner_rows: 0,
        input_base: layout.input_row(),
        picker_divider: layout.divider_bottom_row(),
        picker_start: layout.hint_row(),
        bottom_divider: layout.divider_bottom_row(),
        hint: layout.hint_row(),
        total_rows: layout.rows() - layout.divider_top_row() + 1,
        composer_top_chrome_rows: 0,
    }
}

fn row_text(grid: &Grid, row: u16) -> String {
    let mut buf = String::new();
    grid.row_text(row, &mut buf);
    buf
}

fn row_text_trimmed(grid: &Grid, row: u16) -> String {
    let mut buf = String::new();
    grid.row_text_trimmed(row, &mut buf);
    buf
}

fn dump_grid(grid: &Grid) {
    for row in 1..=grid.rows() {
        let text = row_text_trimmed(grid, row);
        if !text.is_empty() {
            eprintln!("row {row}: '{text}'");
        }
    }
}

/// Asserts `row` starts with `prefix`, once trailing attributes are
/// discarded.
#[track_caller]
pub(crate) fn expect_row_prefix(grid: &Grid, row: u16, prefix: &str) {
    let text = row_text(grid, row);
    if !text.starts_with(prefix) {
        eprintln!("row {row} did not start with '{prefix}': '{text}'");
        dump_grid(grid);
        panic!("row {row} did not start with '{prefix}'");
    }
}

/// Asserts `needle` appears somewhere on the grid.
#[track_caller]
pub(crate) fn expect_grid_contains(grid: &Grid, needle: &str) {
    for row in 1..=grid.rows() {
        if row_text(grid, row).contains(needle) {
            return;
        }
    }
    eprintln!("grid did not contain '{needle}'");
    dump_grid(grid);
    panic!("grid did not contain '{needle}'");
}

/// Asserts `needle` appears nowhere on the grid.
#[track_caller]
pub(crate) fn expect_grid_not_contains(grid: &Grid, needle: &str) {
    for row in 1..=grid.rows() {
        let text = row_text(grid, row);
        if text.contains(needle) {
            panic!("grid unexpectedly contained '{needle}' on row {row}: '{text}'");
        }
    }
}

/// Counts how many times `needle` appears across the whole grid.
pub(crate) fn count_grid_occurrences(grid: &Grid, needle: &str) -> usize {
    (1..=grid.rows())
        .map(|row| row_text(grid, row).matches(needle).count())
        .sum()
}

/// Asserts `row` has no visible content once trailing blanks are dropped.
#[track_caller]
pub(crate) fn expect_row_empty(grid: &Grid, row: u16) {
    let text = row_text_trimmed(grid, row);
    if !text.is_empty() {
        panic!("expected row {row} empty, got: '{text}'");
    }
}

/// Asserts `row`, trimmed, equals `expected` exactly.
#[track_caller]
pub(crate) fn expect_row_trimmed_equals(grid: &Grid, row: u16, expected: &str) {
    let text = row_text_trimmed(grid, row);
    if text != expected {
        panic!("expected row {row} to equal '{expected}', got: '{text}'");
    }
}

/// Finds the first row containing `needle`.
#[track_caller]
pub(crate) fn find_row_containing(grid: &Grid, needle: &str) -> u16 {
    for row in 1..=grid.rows() {
        if row_text(grid, row).contains(needle) {
            return row;
        }
    }
    eprintln!("grid did not contain row text '{needle}'");
    dump_grid(grid);
    panic!("grid did not contain row text '{needle}'");
}

/// Reports whether `needle` appears anywhere on the grid, once each row is
/// trimmed of trailing blanks.
pub(crate) fn grid_contains(grid: &Grid, needle: &str) -> bool {
    (1..=grid.rows()).any(|row| row_text_trimmed(grid, row).contains(needle))
}

/// Test-only physical eviction observer, including automatic wraps.
struct PhysicalHistoryProbe {
    grid: Grid,
    history: String,
}

impl PhysicalHistoryProbe {
    fn new(cols: u16, rows: u16) -> Result<Self, String> {
        let mut grid = Grid::new(cols, rows).map_err(|error| format!("physical probe grid: {error}"))?;
        grid.set_defer_sync_updates(false);
        Ok(Self {
            grid,
            history: String::new(),
        })
    }

    fn feed(&mut self, bytes: &[u8]) -> Result<(), String> {
        for &byte in bytes {
            let top = row_text_trimmed(&self.grid, 1);
            let mut stats = FeedStats::default();
            self.grid
                .feed_with_stats(&[byte], &mut stats)
                .map_err(|error| format!("physical probe feed byte: {error}"))?;
            if stats.scroll_rows != 0 {
                assert_eq!(1, stats.scroll_rows);
                self.history.push_str(&top);
                self.history.push('\n');
            }
        }
        Ok(())
    }
}

fn history_visual_offset(runtime: &TranscriptRuntime) -> u32 {
    match &runtime.transcript_commit_state {
        TranscriptCommitState::Stable(anchor) => anchor.history_visual_offset,
        TranscriptCommitState::Recovering(receipt) => receipt.accepted_history_visual_offset,
        TranscriptCommitState::Invalid => 0,
    }
}

fn capture_physical_frame(harness: &mut Harness, probe: &mut PhysicalHistoryProbe) -> TestResult {
    if harness.read_offset == harness.sink.bytes.len() {
        return Ok(());
    }
    probe
        .feed(&harness.sink.bytes[harness.read_offset..])
        .map_err(|error| format!("physical probe feed: {error}"))?;
    harness.flush()?;
    Ok(())
}

fn capture_retention_frame(harness: &mut Harness, probe: &mut PhysicalHistoryProbe) -> TestResult {
    capture_physical_frame(harness, probe)?;
    for row in 1..=harness.vt.rows() {
        assert_eq!(row_text_trimmed(&probe.grid, row), row_text_trimmed(&harness.vt, row),);
    }
    assert_eq!(harness.vt.cursor_row(), probe.grid.cursor_row());
    Ok(())
}

fn expect_retention_rows(probe: &PhysicalHistoryProbe, harness: &Harness, count: usize) -> TestResult {
    let grid = capture_trimmed_grid(&harness.vt);
    let full = format!("{}{grid}", probe.history);
    let mut previous = 0usize;
    for id in 0..count {
        let marker = format!("ROW_{id:0>4}");
        assert_eq!(1, full.matches(&marker).count(), "marker={marker}");
        let position = full.find(&marker).expect("retention marker");
        assert!(position >= previous);
        previous = position;
    }
    Ok(())
}

fn paint_retention_frame(harness: &mut Harness, probe: &mut PhysicalHistoryProbe) -> TestResult {
    for _ in 0..3 {
        harness.render_footer_frame()?;
        capture_retention_frame(harness, probe)?;
    }
    Ok(())
}

fn retention_row(id: usize) -> String {
    format!("ROW_{id:0>4} immutable sentinel\n")
}

fn wrapped_retention_row(id: usize) -> String {
    format!("ROW_{id:0>4} 界 café repeated words repeated words repeated words repeated words repeated words\n")
}

fn expect_assistant_retention_preserves_history(retention: bool) -> TestResult {
    let mut harness = Harness::init(168, 75, 4)?;
    let mut probe = PhysicalHistoryProbe::new(harness.vt.cols(), harness.vt.rows())?;
    harness.shell.init_viewport(1);
    harness.frame_redraw = true;
    paint_retention_frame(&mut harness, &mut probe)?;
    let mut old_id = None;
    for id in 0..120 {
        let text = retention_row(id);
        let entry_id = harness.shell.stream_assistant_chunk(text.as_bytes());
        if let Some(expected) = old_id {
            assert_eq!(expected, entry_id);
        } else {
            old_id = Some(entry_id);
        }
        if id % 4 == 3 || id == 0 {
            paint_retention_frame(&mut harness, &mut probe)?;
        }
        if id == 0 {
            expect_grid_contains(&harness.vt, "ROW_0000");
        }
    }
    harness.shell.append_raw_transcript_entry(b"\n");
    for id in 120..240 {
        let text = retention_row(id);
        harness.shell.append_raw_transcript_entry(text.as_bytes());
        if id % 4 == 3 {
            paint_retention_frame(&mut harness, &mut probe)?;
        }
    }
    paint_retention_frame(&mut harness, &mut probe)?;
    expect_retention_rows(&probe, &harness, 240)?;
    assert!(probe.history.contains("ROW_0000"));
    let published = probe.history.clone();
    let append = retention_row(240);
    let projected = harness.shell.store.retained_structured_bytes() + append.len();
    harness.shell.store.max_retained_transcript_bytes = if retention { projected - 1 } else { projected + 1 };
    assert_eq!(288, history_visual_offset(&harness.shell));
    harness.shell.stream_assistant_chunk(append.as_bytes());
    if retention {
        let rebased = harness.shell.transcript_commit_diagnostic();
        assert_eq!(167, history_visual_offset(&harness.shell));
        assert_eq!(167, rebased.visual_offset);
    }
    assert_eq!(
        !retention,
        harness
            .shell
            .lookup_assistant_segments(old_id.expect("assistant entry"))
            .is_some()
    );
    paint_retention_frame(&mut harness, &mut probe)?;
    expect_retention_rows(&probe, &harness, 241)?;
    expect_grid_contains(&harness.vt, "ROW_0240");
    harness.shell.store.max_retained_transcript_bytes = usize::MAX;
    for id in 241..331 {
        let text = retention_row(id);
        harness.shell.append_raw_transcript_entry(text.as_bytes());
        if id % 4 == 2 {
            paint_retention_frame(&mut harness, &mut probe)?;
        }
    }
    paint_retention_frame(&mut harness, &mut probe)?;
    expect_retention_rows(&probe, &harness, 331)?;
    assert!(probe.history.starts_with(&published));
    assert_eq!(73, harness.vt.cursor_row());
    Ok(())
}

fn expect_unpainted_retention_identity(reflow: bool) -> TestResult {
    let cols = if reflow { 18 } else { 22 };
    let mut harness = Harness::init(cols, 12, 4)?;
    let mut probe = PhysicalHistoryProbe::new(cols, 12)?;
    harness.shell.init_viewport(1);
    harness.shell.append_raw_transcript_entry("old\n".repeat(20).as_bytes());
    harness.shell.stream_assistant_chunk(if reflow {
        b"alpha beta gamma delta"
    } else {
        b"alpha beta gamma"
    });
    harness.render_transcript_frame()?;
    capture_physical_frame(&mut harness, &mut probe)?;
    expect_grid_contains(&harness.vt, if reflow { "gamma delta" } else { "alpha beta gamma" });
    let committed = match &harness.shell.transcript_commit_state {
        TranscriptCommitState::Stable(anchor) => anchor.flow.clone(),
        _ => panic!("expected stable transcript"),
    };
    harness
        .shell
        .stream_assistant_chunk(if reflow { b" epsilon" } else { b" delta epsilon" });
    let append = b"\nzeta\n";
    harness.shell.store.max_retained_transcript_bytes =
        harness.shell.store.retained_structured_bytes() + append.len() - 1;
    harness.shell.stream_assistant_chunk(append);
    let anchor = match &harness.shell.transcript_commit_state {
        TranscriptCommitState::Stable(anchor) => anchor,
        _ => panic!("expected stable transcript"),
    };
    assert!(committed.ends_with(&anchor.flow));
    harness.render_transcript_frame()?;
    capture_physical_frame(&mut harness, &mut probe)?;
    harness.shell.store.max_retained_transcript_bytes = usize::MAX;
    harness
        .shell
        .stream_assistant_chunk(b"eta\ntheta\niota\nkappa\nlambda\nmu\n");
    for _ in 0..3 {
        harness.render_transcript_frame()?;
        capture_physical_frame(&mut harness, &mut probe)?;
    }
    let grid = capture_trimmed_grid(&harness.vt);
    let full = format!("{}{grid}", probe.history);
    let mut last = 0usize;
    for word in [
        "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa", "lambda", "mu",
    ] {
        let count = full.split([' ', '\n', '\r']).filter(|token| *token == word).count();
        assert_eq!(1, count);
        let position = full[last..]
            .find(word)
            .map(|offset| last + offset)
            .expect("retention word");
        assert!(position >= last);
        last = position + word.len();
    }
    Ok(())
}

/// Asserts every occurrence of `needle` on the grid sits over `expected`
/// background color.
#[track_caller]
pub(crate) fn expect_marker_background(grid: &Grid, marker: char, expected: Color) {
    let mut count = 0usize;
    for row in 1..=grid.rows() {
        for col in 1..=grid.cols() {
            let Some(cell) = grid.cell_at(row, col) else {
                continue;
            };
            if cell.codepoint != marker {
                continue;
            }
            assert_eq!(cell.style.bg, expected, "marker '{marker}' at {row}:{col}");
            count += 1;
        }
    }
    assert!(count > 0, "marker '{marker}' did not appear on the grid");
}

/// Finds the first divider row (a row containing a horizontal line glyph)
/// strictly after `after_row`.
#[track_caller]
pub(crate) fn find_first_divider_row_after(grid: &Grid, after_row: u16) -> u16 {
    const HORIZONTAL: &str = "\u{2500}";
    for row in (after_row + 1)..=grid.rows() {
        if row_text(grid, row).contains(HORIZONTAL) {
            return row;
        }
    }
    panic!("grid did not contain a divider row after row {after_row}");
}

/// Every row, in order, that has visible content once trimmed.
pub(crate) fn first_non_empty_rows(grid: &Grid) -> Vec<u16> {
    (1..=grid.rows())
        .filter(|&row| !row_text_trimmed(grid, row).is_empty())
        .collect()
}

/// Every row of the grid, trimmed and newline-joined.
pub(crate) fn capture_trimmed_grid(grid: &Grid) -> String {
    let mut out = String::new();
    for row in 1..=grid.rows() {
        out.push_str(&row_text_trimmed(grid, row));
        out.push('\n');
    }
    out
}

/// Asserts exactly one blank row separates `content_row` from `footer_row`.
#[track_caller]
pub(crate) fn expect_exactly_one_blank_row_between(grid: &Grid, content_row: u16, footer_row: u16) {
    assert_eq!(content_row + 2, footer_row);
    expect_row_empty(grid, content_row + 1);
}

/// Asserts at least one blank row separates `content_row` from `footer_row`.
#[track_caller]
pub(crate) fn expect_at_least_one_blank_row_between(grid: &Grid, content_row: u16, footer_row: u16) {
    assert!(footer_row >= content_row + 2);
    expect_row_empty(grid, content_row + 1);
}

/// Asserts every row strictly between `content_row` and `next_row` is blank.
#[track_caller]
pub(crate) fn expect_only_blank_rows_between(grid: &Grid, content_row: u16, next_row: u16) {
    assert!(next_row >= content_row + 2);
    for row in (content_row + 1)..next_row {
        expect_row_empty(grid, row);
    }
}

/// Asserts `needle` appears exactly `expected` times across the grid.
#[track_caller]
pub(crate) fn expect_grid_occurrence_count(grid: &Grid, needle: &str, expected: usize) {
    let count = count_grid_occurrences(grid, needle);
    assert_eq!(count, expected, "expected '{needle}' {expected} time(s), found {count}");
}

/// A large skills-catalog transcript body, deterministic and credential-free,
/// used to exercise resize and append behavior against a body wide enough to
/// force reflow.
pub(crate) fn build_large_skill_list_fixture(count: usize) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Visible skills ({count}):");
    for index in 0..count {
        let _ = writeln!(
            out,
            "- skill-{index:03}: deterministic fixed width description segment \
for transcript resize and append validation repeated three times \
without credentials or network access."
        );
    }
    let _ = writeln!(out, "Managed installs ({count}):");
    for index in 0..count {
        let _ = writeln!(
            out,
            "- managed-{index:03}: deterministic fixed width installation description \
for transcript resize and append validation repeated three times \
without credentials or network access."
        );
    }
    out
}

/// Command-output styles with every style sequence empty, matching a
/// terminal that renders styling as nothing.
pub(crate) fn command_output_styles() -> Styles<'static> {
    Styles {
        system_notice_label_style: b"",
        system_notice_text_style: b"",
        reset_style: b"",
        dim_style: b"",
        red_style: b"",
        ..Styles::default()
    }
}

/// Command-output styles with real ANSI SGR sequences, matching a terminal
/// that renders styling.
pub(crate) fn command_output_ansi_styles() -> Styles<'static> {
    Styles {
        system_notice_label_style: b"",
        system_notice_text_style: b"",
        reset_style: b"\x1b[0m",
        dim_style: b"\x1b[2m",
        red_style: b"\x1b[31m",
        ..Styles::default()
    }
}

/// A synthetic scrollback transcript of forty numbered lines, used to probe
/// how resize and append behave once the transcript floor holds real
/// history.
///
/// Starts and completes one tool lifecycle row for resize/footer fixtures.
pub(crate) fn append_completed_tool_status(harness: &mut Harness, label: &str) -> Result<u32, TranscriptRuntimeError> {
    let id = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new(label).expect("a tool call label"));
    harness
        .shell
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: id.clone(),
            presentation_group: None,
            reconciles: None,
            tool_name: ToolName::new("test_tool").expect("tool name"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: Some("{}".to_owned()),
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))?;
    harness
        .shell
        .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(trogonai_harness_types::FinishedTool {
            id,
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, label),
            result: None,
            result_memory: None,
            command_artifact_handle: None,
        }))?;
    Ok(harness
        .shell
        .tool_activity_record(&ToolLifecycleId::new(
            TurnId::new(1),
            ToolCallId::new(label).expect("a tool call label"),
        ))
        .expect("tool activity record")
        .entry
        .get())
}

fn check_next_prompt_admission_preserves_committed_history(
    harness: &mut Harness,
    resize_before_cancel: bool,
) -> TestResult {
    let response = concat!(
        "SCROLLBACK_LINE_01\nSCROLLBACK_LINE_02\nSCROLLBACK_LINE_03\n",
        "SCROLLBACK_LINE_04\nSCROLLBACK_LINE_05\nSCROLLBACK_LINE_06\n",
        "SCROLLBACK_LINE_07\nSCROLLBACK_LINE_08\nSCROLLBACK_LINE_09\n",
        "SCROLLBACK_LINE_10\nSCROLLBACK_LINE_11\nSCROLLBACK_LINE_12\n",
        "SCROLLBACK_LINE_13\nSCROLLBACK_LINE_14\nSCROLLBACK_LINE_15\n",
        "SCROLLBACK_LINE_16\nSCROLLBACK_LINE_17\nSCROLLBACK_LINE_18\n",
        "SCROLLBACK_LINE_19\nSCROLLBACK_LINE_20\nSCROLLBACK_LINE_21\n",
        "SCROLLBACK_LINE_22\nSCROLLBACK_LINE_23\n",
        "\x1b[1mSCROLLBACK_LINE_24"
    );

    harness.shell.init_viewport(1);
    harness.shell.stream_assistant_chunk(response.as_bytes());
    harness.frame_redraw = true;
    harness.render_footer_frame()?;
    harness.flush()?;

    harness.set_composer_draft(&"unsent composer draft ".repeat(8));
    harness.frame_redraw = true;
    harness.render_footer_frame()?;
    harness.flush()?;

    assert!(harness.shell.set_transcript_presentation_depth(TranscriptDepth::Full));
    harness.frame_redraw = true;
    harness.render_footer_frame()?;
    harness.flush()?;
    assert!(harness.shell.set_transcript_presentation_depth(TranscriptDepth::Inline));
    harness.frame_redraw = true;
    harness.render_footer_frame()?;
    harness.flush()?;

    if resize_before_cancel {
        harness.drive_resize(68, 18, 4, true)?;
        harness.frame_redraw = true;
        harness.render_footer_frame()?;
        harness.flush()?;
    }

    harness.shell.stream_assistant_chunk(b" CONTINUED\x1b[0m\n");
    harness.shell.append_semantic_notice(SemanticNotice::new(
        "response",
        NoticeTone::Cancelled,
        "Interrupted by user",
    ));
    assert_eq!(
        harness.shell.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable,
    );

    harness
        .shell
        .write_user_prompt_card(UserTurn::new("NEXT_PROMPT_SCROLL_FIRST"), true, &[])?;
    assert_eq!(
        harness.shell.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable,
        "next prompt invalidated committed history resize={resize_before_cancel}",
    );
    harness.frame_redraw = true;
    harness.render_footer_frame()?;
    harness.flush()?;

    assert!(harness.last_frame.transcript_history_floor_respected);
    assert_eq!(
        harness.last_frame.planned_scroll_rows,
        harness.last_frame.committed_scroll_rows,
    );
    assert_eq!(harness.last_frame.unplanned_scroll_rows, 0);
    assert_eq!(
        harness.shell.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable,
    );
    expect_grid_contains(&harness.vt, "SCROLLBACK_LINE_24");
    expect_grid_contains(&harness.vt, "NEXT_PROMPT_SCROLL_FIRST");
    Ok(())
}

#[cfg(test)]
#[path = "resize_test_support_tests.rs"]
mod tests;
