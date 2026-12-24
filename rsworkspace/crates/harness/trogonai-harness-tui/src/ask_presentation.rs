//! Footerless ask-mode terminal presentation.
//!
//! Drives a minimal transcript-only frame for `trogonai-agent ask` when output modes request a real terminal UI.

use std::cell::RefCell;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use thiserror::Error;
use trogonai_harness_agent::assistant_stream::SemanticPresentationSink;
use trogonai_harness_host::terminal_mode::TerminalMode;
use trogonai_harness_host::terminal_output::{TerminalOutput, TerminalOutputError};
use trogonai_harness_host::terminal_probe::TerminalBackground;
use trogonai_harness_host::terminal_window::{TerminalStream, TerminalWindow};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_render::activity_overlay::ActivityPlacement;
use trogonai_harness_render::code_highlight::Theme as CodeHighlightTheme;
use trogonai_harness_render::color::Rgb;
use trogonai_harness_render::command_output_runtime::set_command_output_render_policy;
use trogonai_harness_render::facade::{RenderTheme, explicit_theme_override, welcome_message};
use trogonai_harness_render::footer_layout::FooterRows;
use trogonai_harness_render::footer_viewport::FooterViewport;
use trogonai_harness_render::frame_builder::{
    BuildFrameOptions, FrameBuilderError, FramePresentation, FrameShell, FrameShellParts, SurfacePainter,
};
use trogonai_harness_render::frame_fixed_point::{
    self, CandidatePreparation, CandidateResolution, FrameFixedPointError,
};
use trogonai_harness_render::frame_layout::{
    ActivityState, BodyMode, CommittedLayoutSnapshot, FooterMeasurement, FrameLayout, PaintPlanOptions,
    PromptTurnReservation, SolveInput,
};
use trogonai_harness_render::frame_retention::TranscriptBodyDisposition;
use trogonai_harness_render::frame_scroll_plan::FrameDocumentAppend;
use trogonai_harness_render::frame_scroll_plan::FrameScrollPlan;
use trogonai_harness_render::frame_surface::FrameSurfaceError;
use trogonai_harness_render::paint_plan::{
    FrameCursorTarget, FrameInvalidationError, FrameInvalidationRange, FrameInvalidationSet,
};
use trogonai_harness_render::render_request::{self, BeginAttemptError, Reason, RenderRequestState};
use trogonai_harness_render::retired_settings::PresentationMode;
use trogonai_harness_render::source_preparation::{self, TranscriptPreparationSource};
use trogonai_harness_render::terminal::{move_cursor_sequence, query_layout};
use trogonai_harness_render::terminal_diff::{FrameCommitResult, FrameSink, FrameSinkWriteResult};
use trogonai_harness_render::theme_protocol::parse_color_fg_bg_light;
use trogonai_harness_render::transcript_blocks::{RawEntryClass, Styles, ToolDetailRecord, TranscriptEntry};
use trogonai_harness_render::transcript_io::{FrameRecorder, enable_shadow_vt, write_lifecycle_terminal_bytes};
use trogonai_harness_render::transcript_painter::{
    self, PreparedTranscriptSurfacePaint, TranscriptPaintHost, TranscriptPainterError,
};
use trogonai_harness_render::transcript_runtime::{
    ResizeObservation, TranscriptCommitDiagnostic, TranscriptCommitDiagnosticState, TranscriptRuntime,
    TranscriptRuntimeError, TranscriptScrollFacts,
};
use trogonai_harness_render::transcript_store::TranscriptStore;
use trogonai_harness_render::transcript_writer::TranscriptWriter;
use trogonai_harness_render::viewport_runtime::{self, ViewportRuntimeHost, ViewportRuntimeState};
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_text::markdown_payload::{CodeBlockPayload, TablePayload};
use trogonai_harness_types::lifecycle::ToolLifecycleEvent;
use trogonai_harness_types::notice::SemanticNotice;
use trogonai_harness_types::{Layout, Metrics, ToolLifecycleId, UserTurn};

pub use crate::constants::{PREPARE_TERMINAL_SEQUENCE, RESTORE_TERMINAL_SEQUENCE};
use crate::cursor_probe::Position;
use crate::resize_runtime::{self, ResizeRuntimeError, ResizeShell};

/// One-based terminal cursor position used during ask startup.
pub type CursorPosition = Position;

/// Failure while driving ask presentation.
#[derive(Debug, Error)]
pub enum AskPresentationError {
    /// The terminal layout could not be queried.
    #[error("terminal layout could not be queried: {0}")]
    Layout(String),
    /// Shadow-terminal setup failed.
    #[error("shadow terminal could not be enabled: {0}")]
    ShadowVt(String),
    /// A frame could not be rendered or committed.
    #[error(transparent)]
    Render(#[from] RenderFailureError),
    /// A tool lifecycle event could not be reduced by the shared transcript
    /// runtime, including a lifecycle event referring to an unknown tool call.
    #[error(transparent)]
    TranscriptRuntime(#[from] TranscriptRuntimeError),
    /// Terminal bytes could not be written.
    #[error(transparent)]
    TerminalOutput(#[from] TerminalOutputError),
    /// Resize geometry could not be applied.
    #[error(transparent)]
    Resize(#[from] ResizeRuntimeError),
    /// A prior operation failed and has not been reported through finish yet.
    #[error("{0}")]
    Pending(String),
}

/// Render-time failure distinct from store errors.
#[derive(Debug, Error)]
pub enum RenderFailureError {
    /// Frame scheduling rejected the attempt.
    #[error(transparent)]
    BeginAttempt(#[from] BeginAttemptError),
    /// Fixed-point layout solving failed.
    #[error(transparent)]
    FixedPoint(#[from] FrameFixedPointError<TranscriptPainterError>),
    /// Frame build or commit failed.
    #[error(transparent)]
    FrameBuilder(#[from] FrameBuilderError),
    /// Prepared transcript state was missing during render.
    #[error("prepared transcript paint was missing")]
    MissingTranscriptPaint,
    /// Resolved transcript target was missing during render.
    #[error("resolved transcript target was missing")]
    MissingResolvedTranscriptTarget,
    /// The frame did not commit.
    #[error("frame commit failed")]
    FrameCommitFailed,
    /// Terminal bytes could not be written.
    #[error(transparent)]
    TerminalOutput(#[from] TerminalOutputError),
}

/// The former name of [`RenderFailureError`].
pub type RenderFailure = RenderFailureError;

/// Inputs for [`Runtime::init_configured`].
pub struct InitConfiguredOptions {
    /// Prompt shown as the user turn.
    pub user: UserTurn,
    /// Whether styled output is suppressed.
    pub no_color: bool,
    /// Destination for terminal bytes.
    pub output: Arc<dyn TerminalOutput + Send + Sync>,
    /// Terminal geometry with a footerless layout.
    pub layout: Layout,
    /// Starting cursor position before the welcome banner.
    pub start_cursor: CursorPosition,
    /// Whether synchronized updates are enabled for frame commits.
    pub sync_updates_enabled: bool,
    /// Whether history reset uses RIS for this terminal.
    pub history_reset_uses_ris: bool,
    /// Application version printed in the welcome banner.
    pub version: String,
    /// Initial render theme.
    pub theme: RenderTheme,
    /// Terminal window used to refresh geometry during render.
    pub terminal_window: Option<Arc<dyn TerminalWindow + Send + Sync>>,
}

/// Footerless ask presentation runtime.
pub struct Runtime {
    inner: Arc<Mutex<Inner>>,
    semantic: Arc<SemanticSink>,
}

struct Inner {
    shell: Shell,
    metrics: Metrics,
    no_color: bool,
    terminal_prepared: bool,
    finished: bool,
    pending_error: Option<String>,
    theme: RenderTheme,
    version: String,
}

struct Shell {
    writer: TranscriptWriter,
    viewport: ViewportRuntimeState,
    shadow_vt: Option<Grid>,
    transcript_paint_requested: bool,
    output: TerminalOutputHandle,
    committed_frame_layout: CommittedLayoutSnapshot,
    sync_updates_enabled: bool,
    history_reset_uses_ris: bool,
    terminal_reset_pending: bool,
    terminal_dimensions_invalid: bool,
    resize_history_row_delta: Option<i32>,
    pending_resize_observation: Option<ResizeObservation>,
    footer_viewport: FooterViewport,
    render_requests: RenderRequestState,
    recorded_resizes: Vec<(u16, u16)>,
    has_committed_frame: bool,
    pending_scroll_compact: bool,
    transcript_band_dirty: bool,
    commit_state: CommitState,
    styles: StoredStyles,
    /// Owns the shared transcript runtime's tool-activity ledger.
    ///
    /// Only its `store` is ever populated (mem-swapped in from
    /// [`TranscriptWriter::store`] for the duration of one lifecycle call);
    /// its own `lifecycle_state` is the durable ledger and every other field
    /// stays at its default because nothing this shell reads reaches them.
    lifecycle_runtime: TranscriptRuntime,
    terminal_window: Option<Arc<dyn TerminalWindow + Send + Sync>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum CommitState {
    #[default]
    Invalid,
    Stable {
        stable_start_line: usize,
        visual_offset: u32,
        layout_id: u64,
    },
}

struct StoredStyles {
    code_highlight_theme: CodeHighlightTheme,
}

struct TerminalOutputHandle {
    output: Arc<dyn TerminalOutput + Send + Sync>,
    recorder: Mutex<Vec<u8>>,
}

impl FrameRecorder for TerminalOutputHandle {
    fn record_stdout(&mut self, bytes: &[u8]) {
        self.recorder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(bytes);
    }
}

struct SemanticSink {
    inner: Arc<Mutex<Inner>>,
}

struct PaintContext<'a> {
    layout: Layout,
    prepared: &'a PreparedTranscriptSurfacePaint,
}

struct BodyPainter<'a> {
    context: PaintContext<'a>,
}

impl Runtime {
    /// Builds ask presentation against an already-known layout and output sink.
    ///
    /// Production startup uses [`Runtime::init`] once host capabilities are
    /// wired; tests and harnesses call this directly.
    pub fn init_configured(options: InitConfiguredOptions) -> Result<Self, AskPresentationError> {
        let mut shell = Shell::new(
            options.layout,
            options.output,
            options.sync_updates_enabled,
            options.history_reset_uses_ris,
            options.terminal_window,
        );
        shell.set_command_output_render_policy(&options.theme);

        let start = normalize_start_cursor(options.layout, options.start_cursor);
        enable_shadow_vt(&mut shell.shadow_vt, options.layout)
            .map_err(|error| AskPresentationError::ShadowVt(error.to_string()))?;
        if let Some(shadow) = shell.shadow_vt.as_mut() {
            let start_row = start.row();
            let start_col = start.col();
            let _ = shadow.feed(move_cursor_sequence(start_row, start_col).as_bytes());
        }
        shell.writer.store.cursor_row = start.row();
        shell.writer.store.cursor_col = start.col();
        shell.viewport.cursor_row = start.row();
        shell.viewport.cursor_col = start.col();

        let runtime = Self::from_shell(shell, options.no_color, options.theme, options.version);

        {
            let mut inner = runtime.lock_inner();
            inner.terminal_prepared = true;
            inner.write_terminal_bytes(PREPARE_TERMINAL_SEQUENCE)?;
            viewport_runtime::init_viewport(&mut inner.shell, start.row());

            let welcome = welcome_message(&inner.version, &inner.theme);
            inner
                .shell
                .writer
                .write_transcript_classified(welcome.as_bytes(), true, RawEntryClass::Welcome);
            inner.shell.append_user_turn_owned(options.user)?;
            inner.render()?;
        }

        Ok(runtime)
    }

    /// Builds ask presentation by querying the live terminal.
    pub fn init(
        window: Arc<dyn TerminalWindow + Send + Sync>,
        mode: &dyn TerminalMode,
        environment: &dyn trogonai_harness_host::env::Environment,
        output: Arc<dyn TerminalOutput + Send + Sync>,
        user: UserTurn,
        no_color: bool,
        version: &str,
    ) -> Result<Self, AskPresentationError> {
        let layout = zero_footer_layout(
            query_layout(window.as_ref(), TerminalStream::StandardOutput, 0)
                .map_err(|error| AskPresentationError::Layout(error.to_string()))?,
        );
        let probe = probe_terminal(mode, environment, layout, no_color);
        Self::init_configured(InitConfiguredOptions {
            user,
            no_color,
            output,
            layout,
            start_cursor: probe.cursor,
            sync_updates_enabled: false,
            history_reset_uses_ris: false,
            version: version.to_owned(),
            theme: probe.theme,
            terminal_window: Some(window),
        })
    }

    fn from_shell(shell: Shell, no_color: bool, theme: RenderTheme, version: String) -> Self {
        let inner = Arc::new(Mutex::new(Inner {
            shell,
            metrics: Metrics::default(),
            no_color,
            terminal_prepared: false,
            finished: false,
            pending_error: None,
            theme,
            version,
        }));
        Self {
            semantic: Arc::new(SemanticSink {
                inner: Arc::clone(&inner),
            }),
            inner,
        }
    }

    fn lock_inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Restores the terminal when the runtime is dropped unfinished.
    pub fn deinit(&self) {
        let mut inner = self.lock_inner();
        if !inner.finished {
            let _ = inner.restore_terminal();
        }
        inner.finished = true;
    }

    /// Semantic sink for streamed assistant blocks.
    #[must_use]
    pub fn semantic_sink(&self) -> Arc<dyn SemanticPresentationSink> {
        Arc::clone(&self.semantic) as Arc<dyn SemanticPresentationSink>
    }

    /// Appends assistant text and repaints.
    pub fn push_text(&self, text: &str) -> Result<(), AskPresentationError> {
        let mut inner = self.lock_inner();
        inner.check_pending_error()?;
        let result = {
            inner.shell.stream_assistant_chunk(text.as_bytes());
            inner.render()
        };
        inner.remember_failure(result)
    }

    /// Applies one tool lifecycle event and repaints.
    pub fn push_tool_lifecycle(&self, event: ToolLifecycleEvent) -> Result<(), AskPresentationError> {
        let mut inner = self.lock_inner();
        inner.check_pending_error()?;
        let finish_batch = matches!(event, ToolLifecycleEvent::TurnFinished(_));
        let result = (|| {
            inner.shell.apply_tool_lifecycle(event)?;
            inner.render()?;
            if finish_batch {
                inner.shell.finish_lifecycle_batch()?;
            }
            Ok(())
        })();
        inner.remember_failure(result)
    }

    /// Appends one diff preview block and repaints.
    pub fn push_diff_block(&self, payload: DiffEntryPayload) -> Result<(), AskPresentationError> {
        let mut inner = self.lock_inner();
        inner.check_pending_error()?;
        let result = {
            inner
                .shell
                .append_raw_transcript_entry_classified(&payload.preview, RawEntryClass::DiffBlock);
            inner.render()
        };
        inner.remember_failure(result)
    }

    /// Appends one semantic notice and repaints.
    pub fn push_notice(&self, notice: SemanticNotice) -> Result<(), AskPresentationError> {
        let mut inner = self.lock_inner();
        inner.check_pending_error()?;
        let result = (|| {
            inner.shell.append_semantic_notice(notice)?;
            inner.render()
        })();
        inner.remember_failure(result)
    }

    /// Restores the terminal and settles deferred failures.
    pub fn finish(&self) -> Result<(), AskPresentationError> {
        let mut inner = self.lock_inner();
        inner.check_pending_error()?;
        if inner.finished {
            return Ok(());
        }
        if inner.shell.render_requests.has_pending() {
            inner.render()?;
        }
        inner.restore_terminal()?;
        inner.finished = true;
        Ok(())
    }

    /// Returns retained entries for tests.
    #[must_use]
    pub fn entries(&self) -> Vec<TranscriptEntry> {
        self.lock_inner().shell.writer.store.command.entries.to_vec()
    }

    /// Returns the committed frame layout for tests.
    #[must_use]
    pub fn committed_frame_layout(&self) -> CommittedLayoutSnapshot {
        self.lock_inner().shell.committed_frame_layout
    }

    /// Returns transcript commit diagnostics for tests.
    #[must_use]
    pub fn transcript_commit_diagnostic(&self) -> TranscriptCommitDiagnostic {
        self.lock_inner().shell.transcript_commit_diagnostic()
    }

    /// Returns command-output styles for tests.
    #[must_use]
    pub fn retained_transcript_styles(&self) -> CodeHighlightTheme {
        self.lock_inner().shell.styles.code_highlight_theme
    }

    /// Returns whether the shadow terminal has a cell for tests.
    #[must_use]
    pub fn shadow_has_cell(&self, row: u16, col: u16) -> bool {
        self.lock_inner()
            .shell
            .shadow_vt
            .as_ref()
            .and_then(|grid| grid.cell_at(row, col))
            .is_some()
    }

    /// Returns the active terminal layout for tests.
    #[must_use]
    pub fn terminal_layout(&self) -> Layout {
        self.lock_inner().shell.writer.layout
    }

    /// Returns lifecycle pin count for tests.
    #[must_use]
    pub fn lifecycle_pin_count(&self) -> usize {
        self.lock_inner().shell.writer.store.lifecycle_pin_count()
    }

    /// Returns the retained detail record for one tool lifecycle identity,
    /// for tests.
    #[must_use]
    pub fn tool_detail(&self, id: &ToolLifecycleId) -> Option<ToolDetailRecord> {
        self.lock_inner()
            .shell
            .writer
            .store
            .command
            .tool_details
            .iter()
            .find(|detail| detail.lifecycle_id.as_ref() == Some(id))
            .cloned()
    }

    /// Returns the number of bytes written to the output sink for tests.
    #[must_use]
    pub fn output_length(&self) -> usize {
        self.lock_inner()
            .shell
            .output
            .recorder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

impl Inner {
    fn check_pending_error(&self) -> Result<(), AskPresentationError> {
        if let Some(message) = &self.pending_error {
            return Err(AskPresentationError::Pending(message.to_string()));
        }
        Ok(())
    }

    fn remember_failure(&mut self, result: Result<(), AskPresentationError>) -> Result<(), AskPresentationError> {
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                if self.pending_error.is_none() {
                    self.pending_error = Some(error.to_string());
                }
                Err(error)
            }
        }
    }

    fn write_terminal_bytes(&mut self, bytes: &str) -> Result<(), AskPresentationError> {
        let output = Arc::clone(&self.shell.output.output);
        write_lifecycle_terminal_bytes(
            output.as_ref(),
            &mut self.shell.output,
            &mut self.shell.shadow_vt,
            &mut self.metrics,
            bytes.as_bytes(),
        )
        .map_err(AskPresentationError::TerminalOutput)
    }

    fn restore_terminal(&mut self) -> Result<(), AskPresentationError> {
        if !self.terminal_prepared {
            return Ok(());
        }
        self.terminal_prepared = false;
        self.write_terminal_bytes(RESTORE_TERMINAL_SEQUENCE)
    }

    fn render(&mut self) -> Result<(), AskPresentationError> {
        self.shell.refresh_geometry(&mut self.metrics)?;
        if self.shell.transcript_paint_requested {
            self.shell.transcript_paint_requested = false;
            self.shell.render_requests.request(Reason::Transcript);
        }
        if !self.shell.render_requests.has_pending() {
            self.shell.render_requests.request(Reason::Transcript);
        }
        let mut render_requests = std::mem::take(&mut self.shell.render_requests);
        let result = (|| {
            let attempt = match render_requests
                .begin_attempt()
                .map_err(RenderFailureError::BeginAttempt)?
            {
                Some(attempt) => attempt,
                None => return Ok(()),
            };
            let mut invalidations = attempt.snapshot.invalidations;
            normalize_frame_invalidations(&self.shell, &mut invalidations);

            let terminal_layout = self.shell.writer.layout;
            let owned_top = self.shell.writer.store.owned_top_row;
            let prior = self.shell.committed_frame_layout;
            let sync_updates_enabled = self.shell.sync_updates_enabled;
            let pending_scroll_compact = self.shell.pending_scroll_compact;
            let terminal_reset_pending = self.shell.terminal_reset_pending;
            let footer_rows = zero_footer_rows(terminal_layout.rows());

            let source = source_preparation::prepare_transcript_source(&self.shell.writer.store, None);
            let prepared = RefCell::new(None::<PreparedTranscriptSurfacePaint>);
            let scroll_facts = RefCell::new(None::<TranscriptScrollFacts>);

            let fixed = {
                let shell = &mut self.shell;
                let source = &source;
                frame_fixed_point::solve(
                    SolveInput {
                        terminal: terminal_layout,
                        owned_top,
                        footer: FooterMeasurement {
                            natural_rows: 0,
                            min_rows: 0,
                            max_rows: 0,
                            ..FooterMeasurement::default()
                        },
                        transcript: source.preview,
                        activity: ActivityState::default(),
                        prompt_turn: PromptTurnReservation::default(),
                        body_mode: BodyMode::Transcript,
                        prior,
                        placement_policy: trogonai_harness_render::frame_layout::FramePlacementPolicy::CompactUntilFull,
                    },
                    |candidate| prepare_transcript_candidate(shell, source, &prepared, &scroll_facts, candidate),
                    |candidate, scroll_plan| resolve_transcript_candidate(&prepared.borrow(), candidate, scroll_plan),
                )
            }
            .map_err(RenderFailureError::FixedPoint)?;

            let prepared = prepared
                .into_inner()
                .ok_or(RenderFailureError::MissingTranscriptPaint)?;
            let scroll_facts = scroll_facts
                .into_inner()
                .ok_or(RenderFailureError::MissingTranscriptPaint)?;
            let paint = &prepared;
            let plan = fixed.layout.to_paint_plan(PaintPlanOptions {
                footer_rows,
                viewport: paint.selection,
                invalidation: invalidations,
                synchronized_update: sync_updates_enabled,
                cursor_target: Some(FrameCursorTarget {
                    row: paint.cursor.row,
                    col: paint.cursor.col,
                    visible: true,
                }),
                preserve_scrollback: !pending_scroll_compact,
                reset_terminal: terminal_reset_pending,
                activity: ActivityPlacement::None,
            });

            let committed_plan = plan;
            let mut body_painter = BodyPainter {
                context: PaintContext {
                    layout: terminal_layout,
                    prepared: paint,
                },
            };
            let presentation = if self.no_color {
                FramePresentation::Neutral
            } else {
                FramePresentation::Styled
            };
            let result = futures_executor::block_on(trogonai_harness_render::frame_builder::build_and_flush_frame(
                &mut self.shell,
                &mut self.metrics,
                BuildFrameOptions {
                    plan,
                    committed_layout: None,
                    body: trogonai_harness_render::frame_builder::FrameBody::Transcript,
                    transcript_body: TranscriptBodyDisposition::Paint,
                    captured_repaint: false,
                    scroll_plan: fixed.scroll_plan,
                    document_append: FrameDocumentAppend::default(),
                    terminal_transition: trogonai_harness_render::terminal_diff::FrameTerminalTransition::None,
                    body_painter: Some(&mut body_painter),
                    footer_painter: None,
                    activity_painter: None,
                    presentation,
                    trace_counters: None,
                    observation: None,
                    tracer: None,
                },
            ))
            .map_err(RenderFailureError::FrameBuilder)?;

            self.shell
                .consume_frame_scroll_commit(fixed.scroll_plan, &result, paint, scroll_facts, committed_plan);
            if !result.is_committed() {
                attempt.restore();
                return Err(RenderFailureError::FrameCommitFailed.into());
            }
            self.shell.has_committed_frame = true;
            self.shell.terminal_reset_pending = false;
            self.shell.transcript_band_dirty = false;
            attempt.commit(0, render_request::ANIMATION_INTERVAL_MS, false);
            Ok(())
        })();
        self.shell.render_requests = render_requests;
        result
    }
}

fn prepare_transcript_candidate(
    shell: &mut Shell,
    source: &TranscriptPreparationSource,
    prepared: &RefCell<Option<PreparedTranscriptSurfacePaint>>,
    scroll_facts: &RefCell<Option<TranscriptScrollFacts>>,
    candidate: FrameLayout,
) -> Result<CandidatePreparation, TranscriptPainterError> {
    prepared.replace(None);
    scroll_facts.replace(None);
    if candidate.transcript_area.is_empty() {
        return Ok(CandidatePreparation {
            inline_advance_rows: 0,
            occupied_transcript_rows: 0,
        });
    }
    let paint = transcript_painter::prepare_transcript_surface_paint_from_source_for_area(
        &shell.writer.store,
        source,
        candidate.transcript_area,
    );
    let facts = plan_transcript_scroll_for_frame(shell, &paint);
    scroll_facts.replace(Some(facts));
    let occupied_transcript_rows = if paint.selection.last_visible_row >= candidate.transcript_area.top {
        paint.selection.last_visible_row - candidate.transcript_area.top + 1
    } else {
        0
    };
    prepared.replace(Some(paint));
    Ok(CandidatePreparation {
        inline_advance_rows: facts.planned_rows.into(),
        occupied_transcript_rows,
    })
}

fn resolve_transcript_candidate(
    prepared: &Option<PreparedTranscriptSurfacePaint>,
    candidate: FrameLayout,
    scroll_plan: FrameScrollPlan,
) -> Result<CandidateResolution, TranscriptPainterError> {
    if candidate.transcript_area.is_empty() {
        return Ok(CandidateResolution {
            occupied_transcript_rows: 0,
        });
    }
    let paint = prepared
        .as_ref()
        .ok_or(TranscriptPainterError::InvalidTranscriptTransition)?;
    let occupied = if paint.selection.last_visible_row >= candidate.transcript_area.top {
        paint.selection.last_visible_row - candidate.transcript_area.top + 1
    } else {
        0
    };
    let _ = scroll_plan;
    Ok(CandidateResolution {
        occupied_transcript_rows: occupied,
    })
}

impl SurfacePainter for BodyPainter<'_> {
    fn paint(
        &mut self,
        surface: &mut trogonai_harness_render::frame_surface::FrameSurface,
    ) -> Result<(), FrameSurfaceError> {
        if surface.plan.transcript_band.is_empty() {
            return Ok(());
        }
        transcript_painter::paint_prepared_transcript_into_surface(self.context.layout, surface, self.context.prepared)
            .map_err(|error| match error {
                TranscriptPainterError::Surface(surface) => surface,
                TranscriptPainterError::InvalidTranscriptTransition => FrameSurfaceError::WriteOutsideBand,
            })?;
        Ok(())
    }
}

#[async_trait]
impl SemanticPresentationSink for SemanticSink {
    async fn table(&self, table: TablePayload) {
        let _ = self.push_table(table).await;
    }

    async fn code_block(&self, block: CodeBlockPayload) {
        let _ = self.push_code_block(block).await;
    }

    async fn thematic_rule(&self) {
        let _ = self.push_thematic_rule().await;
    }
}

impl SemanticSink {
    async fn push_table(&self, table: TablePayload) -> Result<(), AskPresentationError> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.check_pending_error()?;
        let result = {
            inner.shell.append_assistant_table_owned(table);
            inner.render()
        };
        inner.remember_failure(result)
    }

    async fn push_code_block(&self, block: CodeBlockPayload) -> Result<(), AskPresentationError> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.check_pending_error()?;
        let result = {
            inner.shell.append_assistant_code_block_owned(block);
            inner.render()
        };
        if result.is_err() {
            let _ = inner.remember_failure(result);
        }
        Ok(())
    }

    async fn push_thematic_rule(&self) -> Result<(), AskPresentationError> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.check_pending_error()?;
        let result = {
            inner.shell.append_assistant_thematic_rule();
            inner.render()
        };
        inner.remember_failure(result)
    }
}

impl Shell {
    fn new(
        layout: Layout,
        output: Arc<dyn TerminalOutput + Send + Sync>,
        sync_updates_enabled: bool,
        history_reset_uses_ris: bool,
        terminal_window: Option<Arc<dyn TerminalWindow + Send + Sync>>,
    ) -> Self {
        let store = TranscriptStore::default();
        let writer = TranscriptWriter::new(store, layout);
        Self {
            writer,
            viewport: ViewportRuntimeState::new(layout),
            shadow_vt: None,
            transcript_paint_requested: false,
            output: TerminalOutputHandle {
                output,
                recorder: Mutex::new(Vec::new()),
            },
            committed_frame_layout: CommittedLayoutSnapshot::default(),
            sync_updates_enabled,
            history_reset_uses_ris,
            terminal_reset_pending: false,
            terminal_dimensions_invalid: false,
            resize_history_row_delta: None,
            pending_resize_observation: None,
            footer_viewport: FooterViewport::default(),
            render_requests: RenderRequestState::default(),
            recorded_resizes: Vec::new(),
            has_committed_frame: false,
            pending_scroll_compact: false,
            transcript_band_dirty: false,
            commit_state: CommitState::Invalid,
            styles: StoredStyles {
                code_highlight_theme: CodeHighlightTheme::Dark,
            },
            lifecycle_runtime: TranscriptRuntime::default(),
            terminal_window,
        }
    }

    fn set_command_output_render_policy(&mut self, theme: &RenderTheme) {
        self.styles.code_highlight_theme = theme.code_theme();
        let styles = Styles {
            code_highlight_theme: self.styles.code_highlight_theme,
            ..Styles::default()
        };
        set_command_output_render_policy(&mut self.writer.store.command, styles);
    }

    fn append_user_turn_owned(&mut self, turn: UserTurn) -> Result<(), AskPresentationError> {
        self.writer.store.append_user_turn_owned(turn);
        Ok(())
    }

    fn stream_assistant_chunk(&mut self, text: &[u8]) {
        self.writer.store.stream_assistant_chunk(text);
    }

    fn append_raw_transcript_entry_classified(&mut self, text: &[u8], class: RawEntryClass) {
        self.writer.store.append_raw_transcript_entry_classified(text, class);
    }

    fn append_semantic_notice(&mut self, notice: SemanticNotice) -> Result<(), AskPresentationError> {
        self.writer.store.append_semantic_notice_atomic(notice);
        Ok(())
    }

    fn append_assistant_table_owned(&mut self, table: TablePayload) {
        self.writer.store.append_assistant_table_owned(table);
    }

    fn append_assistant_code_block_owned(&mut self, block: CodeBlockPayload) {
        self.writer.store.append_assistant_code_block_owned(block);
    }

    fn append_assistant_thematic_rule(&mut self) {
        self.writer.store.append_assistant_thematic_rule();
    }

    fn refresh_geometry(&mut self, metrics: &mut Metrics) -> Result<(), AskPresentationError> {
        let Some(window) = &self.terminal_window else {
            return Ok(());
        };
        let queried = match query_layout(window.as_ref(), TerminalStream::StandardOutput, 0) {
            Ok(layout) => layout,
            Err(_) => return Ok(()),
        };
        let layout = zero_footer_layout(queried);
        if layout.rows() == self.writer.layout.rows() && layout.cols() == self.writer.layout.cols() {
            return Ok(());
        }
        apply_geometry_resize(self, metrics, layout)
    }

    /// Reduces one tool lifecycle event through the shared transcript
    /// runtime's ledger.
    ///
    /// The runtime owns `store` and `lifecycle_state` together, but this
    /// shell keeps its transcript store on [`TranscriptWriter`] instead, so
    /// the current store is swapped into `lifecycle_runtime` for the
    /// duration of the call and swapped back out once it returns. Both
    /// `apply_tool_lifecycle` and `finish_lifecycle_batch` only write their
    /// `self.store`/`self.lifecycle_state` back on success (they reduce a
    /// clone and assign it back at the end), so an error leaves the swapped-in
    /// store untouched and the swap-out below still restores the writer's
    /// original store unchanged.
    fn apply_tool_lifecycle(&mut self, event: ToolLifecycleEvent) -> Result<(), AskPresentationError> {
        std::mem::swap(&mut self.lifecycle_runtime.store, &mut self.writer.store);
        let result = self.lifecycle_runtime.apply_tool_lifecycle(event);
        std::mem::swap(&mut self.lifecycle_runtime.store, &mut self.writer.store);
        result.map(|_| ()).map_err(AskPresentationError::from)
    }

    /// Releases lifecycle pins for the runtime's finalized turn watermark.
    ///
    /// See [`Shell::apply_tool_lifecycle`] for why the store is swapped in
    /// and back out around the delegated call.
    fn finish_lifecycle_batch(&mut self) -> Result<(), AskPresentationError> {
        std::mem::swap(&mut self.lifecycle_runtime.store, &mut self.writer.store);
        let result = self.lifecycle_runtime.finish_lifecycle_batch();
        std::mem::swap(&mut self.lifecycle_runtime.store, &mut self.writer.store);
        result.map_err(AskPresentationError::from)
    }

    fn transcript_commit_diagnostic(&self) -> TranscriptCommitDiagnostic {
        match self.commit_state {
            CommitState::Stable {
                stable_start_line,
                visual_offset,
                layout_id,
            } => TranscriptCommitDiagnostic {
                state: TranscriptCommitDiagnosticState::Stable,
                stable_start_line: Some(stable_start_line),
                visual_offset,
                layout_id,
                ..TranscriptCommitDiagnostic::default()
            },
            CommitState::Invalid => TranscriptCommitDiagnostic::default(),
        }
    }

    fn consume_frame_scroll_commit(
        &mut self,
        scroll_plan: FrameScrollPlan,
        result: &FrameCommitResult,
        paint: &PreparedTranscriptSurfacePaint,
        scroll_facts: TranscriptScrollFacts,
        committed_plan: trogonai_harness_render::paint_plan::PaintPlan,
    ) {
        if result.is_committed() {
            self.committed_frame_layout = CommittedLayoutSnapshot::from_paint_plan(committed_plan);
            self.commit_state = CommitState::Stable {
                stable_start_line: paint.selection.start_line,
                visual_offset: scroll_facts.target_visual_offset,
                layout_id: self.committed_frame_layout.layout_id,
            };
        }
        let _ = scroll_plan;
    }
}

impl FrameShell for Shell {
    fn frame_parts(&mut self) -> Option<FrameShellParts<'_>> {
        Some(FrameShellParts {
            shadow: self.shadow_vt.as_mut()?,
            sink: &mut self.output,
        })
    }

    fn committed_frame_layout(&self) -> CommittedLayoutSnapshot {
        self.committed_frame_layout
    }

    fn history_reset_uses_ris(&self) -> bool {
        self.history_reset_uses_ris
    }

    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        self.writer.frame_invalidations.append(range)
    }
}

impl FrameSink for TerminalOutputHandle {
    fn write_frame(&mut self, metrics: &mut Metrics, bytes: &[u8]) -> FrameSinkWriteResult {
        let output = Arc::clone(&self.output);
        trogonai_harness_render::transcript_io::write_frame_bytes(output.as_ref(), self, metrics, bytes)
    }
}

impl TranscriptPaintHost for Shell {
    fn layout(&self) -> Layout {
        self.writer.layout
    }

    fn viewport_top_row(&self) -> u16 {
        self.viewport.viewport_top_row
    }

    fn set_viewport_top_row(&mut self, row: u16) {
        self.viewport.viewport_top_row = row;
    }

    fn owned_top_row(&self) -> u16 {
        self.writer.store.owned_top_row
    }

    fn set_owned_top_row(&mut self, row: u16) {
        self.writer.store.owned_top_row = row;
    }

    fn pending_scroll_compact(&self) -> bool {
        self.pending_scroll_compact
    }

    fn set_pending_scroll_compact(&mut self, pending: bool) {
        self.pending_scroll_compact = pending;
    }

    fn set_cursor_row(&mut self, row: u16) {
        self.writer.store.cursor_row = row;
        self.viewport.cursor_row = row;
    }

    fn set_cursor_col(&mut self, col: u16) {
        self.writer.store.cursor_col = col;
        self.viewport.cursor_col = col;
    }

    fn committed_frame_layout(&self) -> CommittedLayoutSnapshot {
        self.committed_frame_layout
    }

    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        self.writer.frame_invalidations.append(range)
    }

    fn ensure_paint_reservation(&mut self) {
        self.writer.store.ensure_paint_reservation();
    }

    fn resize_history_row_delta(&self) -> Option<i32> {
        self.resize_history_row_delta
    }
}

impl ViewportRuntimeHost for Shell {
    fn viewport_runtime_state(&self) -> &ViewportRuntimeState {
        &self.viewport
    }

    fn viewport_runtime_state_mut(&mut self) -> &mut ViewportRuntimeState {
        &mut self.viewport
    }

    fn transcript_entries(&self) -> &[TranscriptEntry] {
        &self.writer.store.command.entries
    }

    fn transcript_bytes(&self) -> &[u8] {
        &self.writer.store.transcript
    }

    fn transcript_styles(&self) -> Styles<'_> {
        self.writer.store.command.command_output_render.styles
    }

    fn invalidate_transcript_anchor(&mut self, reason: &'static str) {
        self.writer.transcript_anchor_invalidation = Some(reason);
        self.commit_state = CommitState::Invalid;
    }

    fn request_transcript_paint(&mut self) {
        self.transcript_paint_requested = true;
    }

    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        self.writer.frame_invalidations.append(range)
    }
}

impl ResizeShell for Shell {
    fn layout(&self) -> Layout {
        self.writer.layout
    }

    fn set_layout(&mut self, layout: Layout) {
        self.writer.layout = layout;
        self.viewport.layout = layout;
        self.writer.store.command.columns = layout.cols();
    }

    fn owned_top_row(&self) -> u16 {
        self.writer.store.owned_top_row
    }

    fn set_owned_top_row(&mut self, row: u16) {
        self.writer.store.owned_top_row = row;
        self.viewport.owned_top_row = row;
    }

    fn viewport_top_row(&self) -> u16 {
        self.viewport.viewport_top_row
    }

    fn set_viewport_top_row(&mut self, row: u16) {
        self.viewport.viewport_top_row = row;
    }

    fn cursor_row(&self) -> u16 {
        self.writer.store.cursor_row
    }

    fn set_cursor_row(&mut self, row: u16) {
        self.writer.store.cursor_row = row;
        self.viewport.cursor_row = row;
    }

    fn cursor_col(&self) -> u16 {
        self.writer.store.cursor_col
    }

    fn set_cursor_col(&mut self, col: u16) {
        self.writer.store.cursor_col = col;
        self.viewport.cursor_col = col;
    }

    fn pending_scroll_compact(&self) -> bool {
        self.pending_scroll_compact
    }

    fn set_pending_scroll_compact(&mut self, pending: bool) {
        self.pending_scroll_compact = pending;
        self.viewport.pending_scroll_compact = pending;
    }

    fn invalidate_transcript_anchor(&mut self, reason: &'static str) {
        self.writer.transcript_anchor_invalidation = Some(reason);
        self.commit_state = CommitState::Invalid;
    }

    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        self.writer.frame_invalidations.append(range)?;
        self.render_requests.request_invalidation(range);
        Ok(())
    }

    fn has_committed_frame(&self) -> bool {
        self.has_committed_frame
    }

    fn terminal_dimensions_invalid(&self) -> bool {
        self.terminal_dimensions_invalid
    }

    fn set_terminal_dimensions_invalid(&mut self, invalid: bool) {
        self.terminal_dimensions_invalid = invalid;
    }

    fn terminal_reset_pending(&self) -> bool {
        self.terminal_reset_pending
    }

    fn set_terminal_reset_pending(&mut self, pending: bool) {
        self.terminal_reset_pending = pending;
    }

    fn resize_history_row_delta(&self) -> Option<i32> {
        self.resize_history_row_delta
    }

    fn set_resize_history_row_delta(&mut self, delta: Option<i32>) {
        self.resize_history_row_delta = delta;
    }

    fn pending_resize_observation(&self) -> Option<ResizeObservation> {
        self.pending_resize_observation
    }

    fn set_pending_resize_observation(&mut self, observation: Option<ResizeObservation>) {
        self.pending_resize_observation = observation;
    }

    fn pending_resize_observation_mut(&mut self) -> Option<&mut ResizeObservation> {
        self.pending_resize_observation.as_mut()
    }

    fn render_requests(&self) -> &RenderRequestState {
        &self.render_requests
    }

    fn render_requests_mut(&mut self) -> &mut RenderRequestState {
        &mut self.render_requests
    }

    fn footer_viewport(&mut self) -> &mut FooterViewport {
        &mut self.footer_viewport
    }

    fn viewport_clear_pending(&self) -> bool {
        self.viewport.viewport_clear_pending
    }

    fn set_viewport_clear_pending(&mut self, pending: bool) {
        self.viewport.viewport_clear_pending = pending;
        self.writer.viewport_clear_pending = pending;
    }

    fn min_visible_viewport_rows(&self) -> u16 {
        self.viewport.min_visible_viewport_rows
    }

    fn mark_transcript_dirty(&mut self) {
        self.transcript_band_dirty = true;
        self.transcript_paint_requested = true;
        self.render_requests.request(Reason::Transcript);
    }

    fn record_resize(&mut self, cols: u16, rows: u16) {
        self.recorded_resizes.push((cols, rows));
    }

    fn request_terminal_reset_after_resize(
        &mut self,
        history_row_delta: Option<i32>,
    ) -> Result<(), ResizeRuntimeError> {
        let min_body_rows = self.viewport.min_visible_viewport_rows;
        self.viewport.reflow_clear_guard_rows = 0;
        self.resize_history_row_delta = None;
        self.set_viewport_clear_pending(false);
        self.render_requests.clear_pending_invalidations();
        self.footer_viewport.has_frame = false;
        self.footer_viewport.clear_external_invalidation();
        self.terminal_reset_pending = true;
        viewport_runtime::init_viewport_with_reserved_rows(self, 1, min_body_rows);
        self.writer.store.cursor_row = self.viewport.cursor_row;
        self.writer.store.cursor_col = self.viewport.cursor_col;
        self.writer.store.owned_top_row = self.viewport.owned_top_row;
        self.pending_scroll_compact = self.viewport.pending_scroll_compact;
        self.resize_history_row_delta = history_row_delta;
        Ok(())
    }
}

impl source_preparation::TranscriptPreparationState for Shell {
    fn entries(&self) -> &[TranscriptEntry] {
        &self.writer.store.command.entries
    }

    fn tool_details(&self) -> &[trogonai_harness_render::transcript_blocks::ToolDetailRecord] {
        &self.writer.store.command.tool_details
    }

    fn command_output_blocks(&self) -> &[trogonai_harness_render::command_output_runtime::CommandOutputBlock] {
        &self.writer.store.command.command_output_blocks
    }

    fn folded_command_blocks(&self) -> &[trogonai_harness_render::command_output_runtime::FoldedCommandBlock] {
        &self.writer.store.command.folded_command_blocks
    }

    fn transcript_bytes(&self) -> &[u8] {
        &self.writer.store.transcript
    }

    fn columns(&self) -> u16 {
        self.writer.store.columns()
    }

    fn command_output_render_policy(
        &self,
    ) -> trogonai_harness_render::command_output_runtime::CommandOutputRenderPolicy<'_> {
        self.writer.store.command.command_output_render
    }

    fn presentation_mode(&self) -> PresentationMode {
        self.writer.store.presentation_mode
    }

    fn cursor_row(&self) -> u16 {
        self.writer.store.cursor_row
    }

    fn cursor_col(&self) -> u16 {
        self.writer.store.cursor_col
    }

    fn replaceable_row(&self) -> u16 {
        self.writer.store.replaceable_row
    }

    fn replaceable_last_line(&self) -> bool {
        self.writer.store.replaceable_last_line
    }

    fn replaceable_start(&self) -> usize {
        self.writer.store.replaceable_start
    }

    fn max_transcript_bytes(&self) -> usize {
        self.writer.store.max_transcript_bytes
    }

    fn transcript_cache_origin_untrimmed(&self) -> bool {
        self.writer.store.transcript_cache_origin_untrimmed
    }
}

/// Zeroes footer rows so the transcript occupies the full terminal height.
#[must_use]
pub fn zero_footer_layout(layout: Layout) -> Layout {
    Layout::from_geometry(
        layout.rows(),
        layout.cols(),
        layout.rows(),
        layout.rows(),
        layout.rows(),
        layout.rows(),
        layout.rows(),
    )
}

/// Returns footer row positions that occupy no terminal space.
#[must_use]
pub fn zero_footer_rows(rows: u16) -> FooterRows {
    FooterRows {
        top: rows,
        top_divider: rows,
        banner: rows,
        banner_active: false,
        banner_rows: 0,
        input_base: rows,
        picker_divider: rows,
        picker_start: rows,
        bottom_divider: rows,
        hint: rows,
        total_rows: 0,
        composer_top_chrome_rows: 0,
    }
}

/// Normalizes the startup cursor to the first column of the next row.
#[must_use]
pub fn normalize_start_cursor(layout: Layout, cursor: CursorPosition) -> CursorPosition {
    let row = cursor.row().clamp(1, layout.rows());
    let col = cursor.col().clamp(1, layout.cols());
    let row = if col > 1 && row < layout.rows() {
        row.saturating_add(1)
    } else {
        row
    };
    Position::new(row, 1).unwrap_or(cursor)
}

struct TerminalProbeResult {
    cursor: CursorPosition,
    theme: RenderTheme,
}

fn probe_terminal(
    mode: &dyn TerminalMode,
    environment: &dyn trogonai_harness_host::env::Environment,
    layout: Layout,
    no_color: bool,
) -> TerminalProbeResult {
    let fallback_cursor = Position::new(layout.rows(), 1).unwrap_or(Position::HOME);
    let fallback_light = !no_color && explicit_theme_override(environment).unwrap_or(false);
    let mut result = TerminalProbeResult {
        cursor: fallback_cursor,
        theme: RenderTheme::new(fallback_light, None),
    };

    if !mode.stdin_is_interactive() {
        return result;
    }
    let Ok(mut raw_mode) = mode.enter_raw() else {
        return result;
    };

    if !no_color && explicit_theme_override(environment).is_none() {
        if let Ok(background) = mode.query_background() {
            result.theme = theme_from_background(background);
        } else if environment
            .var("COLORFGBG")
            .is_some_and(|value| parse_color_fg_bg_light(&value))
        {
            result.theme = RenderTheme::new(true, None);
        }
    }

    if let Ok(position) = mode.query_cursor_position()
        && let Some(cursor) = Position::new(position.row(), position.col())
    {
        result.cursor = cursor;
    }

    let _ = raw_mode.restore();
    result
}

fn theme_from_background(background: TerminalBackground) -> RenderTheme {
    RenderTheme::new(
        background.light,
        Some(Rgb::new(background.rgb.red, background.rgb.green, background.rgb.blue)),
    )
}

fn apply_geometry_resize(
    shell: &mut Shell,
    metrics: &mut Metrics,
    new_layout: Layout,
) -> Result<(), AskPresentationError> {
    resize_runtime::apply_resize_with_layout(shell, metrics, new_layout, true, &Tracer::disabled())?;
    Ok(())
}

fn normalize_frame_invalidations(shell: &Shell, pending: &mut FrameInvalidationSet) {
    if shell.writer.layout.rows() == 0 {
        return;
    }
    let len = usize::from(pending.len);
    for range in &mut pending.items[..len] {
        if range.bottom <= shell.writer.layout.rows() && range.top <= range.bottom {
            continue;
        }
        range.top =
            if shell.writer.store.owned_top_row == 0 || shell.writer.store.owned_top_row > shell.writer.layout.rows() {
                1
            } else {
                shell.writer.store.owned_top_row
            };
        range.bottom = shell.writer.layout.rows();
    }
}

fn plan_transcript_scroll_for_frame(shell: &Shell, prepared: &PreparedTranscriptSurfacePaint) -> TranscriptScrollFacts {
    let target_visual_offset = prepared.source_visual_offset();
    if shell.terminal_reset_pending {
        return TranscriptScrollFacts {
            target_visual_offset,
            recovery_rebase: true,
            ..TranscriptScrollFacts::default()
        };
    }
    let source_visual_offset = match shell.commit_state {
        CommitState::Stable { visual_offset, .. } => visual_offset,
        CommitState::Invalid => prepared.source_visual_offset(),
    };
    let semantic_rows = prepared.source_total_visual_rows().saturating_sub(source_visual_offset);
    let planned_rows = u16::try_from(semantic_rows).unwrap_or(u16::MAX);
    TranscriptScrollFacts {
        source_visual_offset,
        target_visual_offset,
        semantic_rows,
        semantic_progress_rows: semantic_rows,
        planned_rows,
        source_compatible: true,
        ..TranscriptScrollFacts::default()
    }
}

#[cfg(test)]
#[path = "ask_presentation_tests.rs"]
mod tests;
