//! Shared retained transcript, composer, and frame publication for terminal hosts.

use futures_util::FutureExt;
use std::cell::RefCell;
use trogonai_harness_host::terminal_output::TerminalOutput;
use trogonai_harness_output::ActivityProjection;
use trogonai_harness_render::activity_overlay::ActivityPlacement;
use trogonai_harness_render::activity_placement;
use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_render::footer_render_input::{RenderContext, activity_projection_rows};
use trogonai_harness_render::footer_surface_frame::{
    FooterFramePaintTrace, SurfaceFooterComposerInput, SurfaceFooterMeasurement, SurfaceFooterShell,
    commit_surface_footer_frame, current_surface_footer_transcript_state, measure_surface_footer,
    prepare_measured_surface_footer_frame_for_plan, resolve_candidate_frame_invalidations,
};
use trogonai_harness_render::footer_viewport::{FooterViewport, paint_footer_into_surface};
use trogonai_harness_render::frame_builder::{
    BuildFrameOptions, FrameBody, FramePresentation, TranscriptBodyDisposition, build_and_flush_frame,
};
use trogonai_harness_render::frame_fixed_point::{self, CandidatePreparation, CandidateResolution};
use trogonai_harness_render::frame_layout::{
    ActivityState, BodyMode, CommittedLayoutSnapshot, FrameLayout, FramePlacementPolicy, PaintPlanOptions,
    PromptTurnReservation, SolveInput, Thinking,
};
use trogonai_harness_render::frame_retention::transcript_area_has_destructive_invalidation;
use trogonai_harness_render::frame_scroll_plan::FrameScrollPlan;
use trogonai_harness_render::paint_plan::{FrameCursorTarget, FrameInvalidationSet};
use trogonai_harness_render::render_request::{AttemptSnapshot, Reason, RenderRequestState};
use trogonai_harness_render::shimmer_runtime::{ActivityPaintInput, ActivityPaintStyle, paint_activity_into_surface};
use trogonai_harness_render::source_preparation::TranscriptPreparationSource;
use trogonai_harness_render::terminal_diff::FrameTerminalTransition;
use trogonai_harness_render::transcript_painter::{
    PreparedTranscriptSurfacePaint, TranscriptPainterError, paint_prepared_transcript_into_surface,
};
use trogonai_harness_render::transcript_runtime::{
    ResolvedTranscriptTarget, TranscriptRuntime, TranscriptRuntimeError, TranscriptScrollFacts,
    TranscriptTargetConditions, TranscriptTransitionConditions,
};
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_types::{Metrics, UnixMillis};

/// Borrowed host state for one retained terminal frame.
pub struct RetainedFrameRenderer<'a, 'context> {
    /// Terminal destination.
    pub output: &'a dyn TerminalOutput,
    /// Canonical presentation and publication state.
    pub transcript: &'a mut TranscriptRuntime,
    /// Authoritative physical terminal shadow.
    pub shadow: Option<&'a mut Grid>,
    /// Render metrics.
    pub metrics: &'a mut Metrics,
    /// Committed composer geometry.
    pub footer_viewport: &'a mut FooterViewport,
    /// Footer diagnostic state.
    pub footer_trace: &'a mut FooterFramePaintTrace,
    /// Current editor projection.
    pub composer: SurfaceFooterComposerInput<'a>,
    /// Current application and menu projection.
    pub context: &'a RenderContext<'context>,
    /// Active approval, if any.
    pub approval: Option<trogonai_harness_permissions::approval_prompt::Projection<'a, 'static>>,
    /// Host cleanup required before a terminal reset.
    pub before_terminal_reset: &'a mut dyn FnMut(),
}

impl crate::app_render_runtime::FrameRenderer for RetainedFrameRenderer<'_, '_> {
    type Error = String;

    fn render_frame(
        &mut self,
        snapshot: AttemptSnapshot,
        _requests: &mut RenderRequestState,
    ) -> Result<crate::app_render_runtime::FrameRenderOutcome, Self::Error> {
        let layout = self.transcript.layout;
        let composer = SurfaceFooterComposerInput {
            text: self.composer.text,
            cursor: self.composer.cursor,
            selection: self.composer.selection,
            ..SurfaceFooterComposerInput::default()
        };
        let mut force_redraw = snapshot.reasons.contains(Reason::FirstFrame);
        let measurement = measure_surface_footer(self.transcript, self.approval, self.context, composer)
            .map_err(|error| format!("measure footer: {error}"))?;
        let (footer_reservation_changed, replay_displaced_footer_history) = {
            let footer_shell = SurfaceFooterShell {
                runtime: self.transcript,
                footer_viewport: self.footer_viewport,
                footer_trace: self.footer_trace,
            };
            (
                measurement.changes_footer_reservation(&footer_shell),
                measurement.replays_displaced_transcript_history(&footer_shell),
            )
        };
        let mut source = self.transcript.cached_transcript_source();
        source.ensure_line_index();
        let prepared_cell = RefCell::new(None::<PreparedTranscriptSurfacePaint>);
        let scroll_facts_cell = RefCell::new(None::<TranscriptScrollFacts>);
        let resolved_target_cell = RefCell::new(None::<ResolvedTranscriptTarget>);
        let activity = match &measurement.activity_projection {
            ActivityProjection::None => ActivityState::None,
            ActivityProjection::TurnThinking { .. } => ActivityState::thinking_after_user_turn(),
            ActivityProjection::ToolSlot {
                active, thinking_label, ..
            } => {
                if *active {
                    ActivityState::Thinking(Thinking {
                        activity_rows: activity_projection_rows(&measurement.activity_projection, layout.cols()),
                        tool_before_activity: thinking_label.is_some(),
                        ..Thinking::default()
                    })
                } else {
                    ActivityState::None
                }
            }
        };
        let solve_input = SolveInput {
            terminal: layout,
            owned_top: self.transcript.viewport.owned_top_row,
            footer: measurement.frame_layout_measurement(),
            transcript: source.preview,
            activity,
            prompt_turn: PromptTurnReservation::default(),
            body_mode: BodyMode::Transcript,
            prior: self.transcript.committed_frame_layout,
            placement_policy: FramePlacementPolicy::CompactUntilFull,
        };
        let solved = {
            let solve_context = RefCell::new(RetainedFrameSolveContext {
                transcript: self.transcript,
                footer_viewport: self.footer_viewport,
                source: &source,
                measurement: &measurement,
                footer_reservation_changed,
                replay_displaced_footer_history,
                attempt_invalidations: snapshot.invalidations,
                prepared_cell: &prepared_cell,
                scroll_facts_cell: &scroll_facts_cell,
                resolved_target_cell: &resolved_target_cell,
            });
            frame_fixed_point::solve(
                solve_input,
                |candidate| solve_context.borrow_mut().prepare_candidate(candidate),
                |candidate, scroll_plan| solve_context.borrow_mut().resolve_candidate(candidate, scroll_plan),
            )
        };
        let fixed_point = match solved {
            Ok(fixed_point) => fixed_point,
            Err(frame_fixed_point::FrameFixedPointError::Candidate(error)) => {
                return Err(format!("frame solve: {error}"));
            }
            Err(frame_fixed_point::FrameFixedPointError::InvalidFrameScrollPlan) => {
                return Err("frame solve: invalid frame scroll plan".to_owned());
            }
        };
        let footer_rows = measurement.frame_layout_rows(layout.rows(), fixed_point.layout.footer_area.top);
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
            current_surface_footer_transcript_state(self.transcript).selection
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
            invalidation: snapshot.invalidations,
            synchronized_update: true,
            cursor_target: Some(cursor_target),
            preserve_scrollback: !self.transcript.viewport.pending_scroll_compact,
            reset_terminal: self.transcript.terminal_reset_pending,
        });
        let mut footer_shell = SurfaceFooterShell {
            runtime: self.transcript,
            footer_viewport: self.footer_viewport,
            footer_trace: self.footer_trace,
        };
        let mut footer = prepare_measured_surface_footer_frame_for_plan(
            &mut footer_shell,
            &mut force_redraw,
            self.approval,
            self.context,
            &measurement,
            plan,
            snapshot.invalidations,
        )
        .map_err(|error| format!("prepare footer frame: {error}"))?;
        let mut transition = match prepared_paint.clone() {
            Some(mut prepared) => Some(
                footer_shell
                    .runtime
                    .finalize_transcript_transition_for_frame(
                        &source,
                        &mut prepared,
                        CommittedLayoutSnapshot::from_paint_plan(footer.paint),
                        &footer.paint,
                        fixed_point.scroll_plan,
                        TranscriptTransitionConditions {
                            footer_reservation_changed,
                            replay_displaced_footer_history,
                        },
                    )
                    .map_err(|error| format!("finalize transition: {error}"))?,
            ),
            None => None,
        };
        let document_append = if footer.paint.reset_terminal {
            trogonai_harness_render::frame_scroll_plan::FrameDocumentAppend {
                bytes: trogonai_harness_render::transcript_painter::prepare_reset_replay_document(
                    trogonai_harness_render::transcript_painter::TranscriptPaintContext {
                        layout,
                        replaceable_last_line: false,
                        replaceable_start: 0,
                        replaceable_row: 0,
                    },
                    &source.bytes,
                    &source.transcript_visible_lines,
                    &source.transcript_line_visual_rows,
                    source.hard_lines_end_with_newline,
                    layout.rows().saturating_sub(footer.paint.transcript_band.bottom),
                )
                .map_err(|error| error.to_string())?,
                reset_replay: true,
                ..Default::default()
            }
        } else {
            transition
                .as_ref()
                .map(|transition| transition.document_append.clone())
                .unwrap_or_default()
        };
        let transcript_body = transition
            .as_ref()
            .map(|transition| transition.body_disposition)
            .unwrap_or(TranscriptBodyDisposition::Paint);
        let activity_label = if measurement.active_label_present {
            String::from_utf8_lossy(&measurement.active_label).into_owned()
        } else {
            String::from("• Thinking")
        };
        let thinking_blink = trogonai_harness_output::activity::activity_blink_visible(
            &self.context.stream,
            UnixMillis::new(self.context.now_ms),
        );
        let mut body_painter = |surface: &mut trogonai_harness_render::frame_surface::FrameSurface| {
            if surface.plan.transcript_band.is_empty() {
                return Ok(());
            }
            let prepared = prepared_paint
                .as_ref()
                .ok_or(trogonai_harness_render::frame_surface::FrameSurfaceError::OwnerConflict)?;
            paint_prepared_transcript_into_surface(layout, surface, prepared)
                .map(|_| ())
                .map_err(|error| match error {
                    TranscriptPainterError::Surface(error) => error,
                    TranscriptPainterError::InvalidTranscriptTransition => {
                        trogonai_harness_render::frame_surface::FrameSurfaceError::OwnerConflict
                    }
                })
        };
        let mut footer_painter = |surface: &mut trogonai_harness_render::frame_surface::FrameSurface| {
            paint_footer_into_surface(surface, &footer.composed).map(|_| ())
        };
        let mut activity_painter = |surface: &mut trogonai_harness_render::frame_surface::FrameSurface| {
            if matches!(measurement.activity_projection, ActivityProjection::None) {
                return Ok(());
            }
            paint_activity_into_surface(
                surface,
                ActivityPaintInput {
                    label: &activity_label,
                    tool_label: None,
                    shimmer_pos: self.context.shimmer_pos,
                    style: ActivityPaintStyle::Thinking,
                    thinking_blink,
                },
                &RenderTheme::default(),
                None,
            )
            .map_err(|_| trogonai_harness_render::frame_surface::FrameSurfaceError::OutOfMemory)?;
            Ok(())
        };
        if footer.paint.reset_terminal && !footer_shell.runtime.full_transcript_active() {
            (self.before_terminal_reset)();
        }
        let scroll_plan = fixed_point.scroll_plan;
        let mut ignored_recording = |_: &[u8]| {};
        let mut sink = TranscriptRuntime::frame_sink(self.output, &mut ignored_recording);
        let committed_layout = footer_shell.runtime.committed_frame_layout;
        let mut frame_shell = crate::app_render_runtime::SurfaceFrameShell::new(
            self.shadow.as_deref_mut(),
            &mut sink,
            footer_shell.runtime,
            committed_layout,
            footer_shell.runtime.history_reset_uses_ris,
        );
        let result = build_and_flush_frame(
            &mut frame_shell,
            self.metrics,
            BuildFrameOptions {
                plan: footer.paint,
                committed_layout: None,
                body: FrameBody::Transcript,
                transcript_body,
                captured_repaint: false,
                scroll_plan,
                document_append,
                terminal_transition: FrameTerminalTransition::None,
                body_painter: Some(&mut body_painter),
                footer_painter: Some(&mut footer_painter),
                activity_painter: Some(&mut activity_painter),
                presentation: if self.context.no_color {
                    FramePresentation::Monochrome
                } else {
                    FramePresentation::Styled
                },
                trace_counters: None,
                observation: None,
                tracer: None,
            },
        )
        .now_or_never()
        .ok_or("native frame sink yielded")?
        .map_err(|error| error.to_string())?;

        footer_shell
            .runtime
            .consume_frame_scroll_commit(scroll_plan, result, transition.as_mut());
        if result.is_committed() {
            footer_shell.runtime.committed_frame_layout = CommittedLayoutSnapshot::from_paint_plan(footer.paint);
            footer_shell.runtime.has_committed_frame = true;
            footer_shell.runtime.has_painted_transcript = true;
            footer_shell.runtime.transcript_band_dirty = false;
            footer_shell.runtime.terminal_reset_pending = false;
            commit_surface_footer_frame(&mut footer_shell, &mut footer, Some(&measurement));
        }

        Ok(crate::app_render_runtime::FrameRenderOutcome::Attempted(
            crate::app_render_runtime::FrameAttemptResult {
                shadow_state: result.shadow_state,
                animation_visible: false,
                yolo_warning_visible: false,
            },
        ))
    }
}

struct RetainedFrameSolveContext<'solve> {
    transcript: &'solve mut TranscriptRuntime,
    footer_viewport: &'solve mut FooterViewport,
    source: &'solve TranscriptPreparationSource,
    measurement: &'solve SurfaceFooterMeasurement,
    footer_reservation_changed: bool,
    replay_displaced_footer_history: bool,
    attempt_invalidations: FrameInvalidationSet,
    prepared_cell: &'solve RefCell<Option<PreparedTranscriptSurfacePaint>>,
    scroll_facts_cell: &'solve RefCell<Option<TranscriptScrollFacts>>,
    resolved_target_cell: &'solve RefCell<Option<ResolvedTranscriptTarget>>,
}

impl RetainedFrameSolveContext<'_> {
    fn prepare_candidate(&mut self, candidate: FrameLayout) -> Result<CandidatePreparation, TranscriptRuntimeError> {
        self.prepared_cell.borrow_mut().take();
        *self.resolved_target_cell.borrow_mut() = None;
        *self.scroll_facts_cell.borrow_mut() = None;
        let mut inline_advance_rows = 0_u32;
        let mut occupied_transcript_rows = candidate.transcript_area.height();
        if !candidate.transcript_area.is_empty() {
            let mut paint = self.transcript.prepare_transcript_surface_paint_from_source_for_frame(
                self.source,
                candidate.transcript_area,
                self.footer_reservation_changed,
            );
            let facts = self.transcript.prepare_transcript_scroll_facts_for_frame(
                self.source,
                &mut paint,
                self.footer_reservation_changed,
                self.replay_displaced_footer_history,
            )?;
            inline_advance_rows = u32::from(facts.planned_rows);
            occupied_transcript_rows = if paint.selection.last_visible_row >= candidate.transcript_area.top {
                paint.selection.last_visible_row - candidate.transcript_area.top + 1
            } else {
                0
            };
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
        let footer_rows = self
            .measurement
            .frame_layout_rows(self.transcript.layout.rows(), candidate.footer_area.top);
        let mut candidate_plan = candidate.to_paint_plan(PaintPlanOptions {
            footer_rows,
            viewport: prepared_paint.selection,
            activity: ActivityPlacement::None,
            invalidation: FrameInvalidationSet::empty(),
            synchronized_update: true,
            cursor_target: Some(FrameCursorTarget {
                row: prepared_paint.cursor.row,
                col: prepared_paint.cursor.col,
                visible: true,
            }),
            preserve_scrollback: !self.transcript.viewport.pending_scroll_compact,
            reset_terminal: self.transcript.terminal_reset_pending,
        });
        let mut footer_trace = FooterFramePaintTrace::default();
        let footer_shell = SurfaceFooterShell {
            runtime: self.transcript,
            footer_viewport: self.footer_viewport,
            footer_trace: &mut footer_trace,
        };
        candidate_plan.invalidation = resolve_candidate_frame_invalidations(
            &footer_shell,
            candidate_plan,
            Some(self.measurement.frame_invalidation_update()),
            self.attempt_invalidations,
        )
        .map_err(|_| TranscriptRuntimeError::InvalidFrameInvalidationRange)?;
        let destructive_invalidation = transcript_area_has_destructive_invalidation(
            self.transcript.committed_frame_layout.transcript_area,
            candidate_plan.invalidation,
        );
        let resolved = self.transcript.resolve_transcript_transition_target_for_frame(
            self.source,
            &mut prepared_paint,
            CommittedLayoutSnapshot::from_layout(candidate),
            scroll_plan,
            scroll_facts,
            TranscriptTargetConditions {
                destructive_invalidation,
                activity_overlay_active: false,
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
