//! Retained terminal presentation shared with the native application.

use trogonai_harness_core::app_render_runtime::{AppRenderRuntime, FrameFlush, FrameGeometry};
use trogonai_harness_core::full_transcript_surface::FullTranscriptSurface;
use trogonai_harness_core::input_full_transcript_runtime::ScrollStep;
use trogonai_harness_core::retained_frame::RetainedFrameRenderer;
use trogonai_harness_host::terminal_output::TerminalOutput;
use trogonai_harness_input::MouseWheel;
use trogonai_harness_render::facade::{RenderTheme, welcome_message};
use trogonai_harness_render::footer_render_input::RenderContext;
use trogonai_harness_render::footer_surface_frame::{FooterFramePaintTrace, SurfaceFooterComposerInput};
use trogonai_harness_render::footer_viewport::FooterViewport;
use trogonai_harness_render::frame_layout::CommittedLayoutSnapshot;
use trogonai_harness_render::render_request::Reason;
use trogonai_harness_render::transcript_runtime::TranscriptRuntime;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_types::{Layout, Metrics, Span};

use crate::{Runtime, WasiTerminalOutput};

pub(crate) mod feedback;

#[derive(Default)]
pub(crate) struct Rendering {
    pub(crate) transcript: TranscriptRuntime,
    active: bool,
    shadow: Option<Grid>,
    metrics: Metrics,
    footer_viewport: FooterViewport,
    footer_trace: FooterFramePaintTrace,
    composer: String,
    cursor: usize,
    selection: Option<Span>,
    /// The full-transcript screen, when Ctrl+O has given it the terminal.
    pub(crate) full_transcript: FullTranscriptSurface,
    status: feedback::TurnStatus,
}

impl Runtime {
    pub(crate) fn redraw_interaction(&self) {
        if self.interaction.take_redraw() {
            let mut rendering = self.rendering.borrow_mut();
            rendering.transcript.render_requests.request(Reason::Modal);
            rendering.request_footer();
        }
    }
    pub(crate) fn write_transcript_block(&self, text: &str) -> Result<(), String> {
        self.rendering
            .borrow_mut()
            .transcript
            .write_transcript(text.as_bytes(), true);
        trogonai_harness_core::app::AppRuntimeComposition::flush_requested_frame(self, false, false, false)
    }
}

impl Rendering {
    pub(crate) fn request_footer(&mut self) {
        self.transcript.render_requests.request(Reason::Footer);
    }

    pub(crate) fn initialize(&mut self, rows: u16, cols: u16, version: &str) -> Result<(), String> {
        self.geometry(rows, cols)?;
        self.active = true;
        self.transcript
            .reset_visual_epoch(welcome_message(version, &RenderTheme::default()).as_bytes());
        self.transcript.render_requests.request(Reason::FirstFrame);
        Ok(())
    }

    pub(crate) fn deactivate(&mut self) {
        self.active = false;
    }

    pub(crate) fn clear(&mut self) {
        self.transcript
            .reset_visual_epoch(welcome_message(env!("CARGO_PKG_VERSION"), &RenderTheme::default()).as_bytes());
        self.transcript.terminal_reset_pending = true;
        self.transcript.render_requests.request(Reason::Transcript);
    }

    pub(crate) fn update_composer(&mut self, text: &str, cursor: usize, selection: Option<Span>) -> Result<(), String> {
        if !text.is_char_boundary(cursor)
            || selection.is_some_and(|span| !text.is_char_boundary(span.start()) || !text.is_char_boundary(span.end()))
        {
            return Err("composer cursor or selection is outside its text".to_owned());
        }
        self.composer = text.to_owned();
        self.cursor = cursor;
        self.selection = selection;
        self.transcript.render_requests.request(Reason::Footer);
        Ok(())
    }

    fn geometry(&mut self, rows: u16, cols: u16) -> Result<(), String> {
        let layout = Layout::from_size(rows, cols, trogonai_harness_core::app::FOOTER_ROWS)
            .map_err(|error| error.to_string())?;
        if self.transcript.layout != layout {
            self.transcript.layout = layout;
            self.transcript.viewport = trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout);
            self.transcript.committed_frame_layout = CommittedLayoutSnapshot::default();
            self.transcript.terminal_reset_pending = true;
            self.transcript.render_requests.request(Reason::Resize);
            self.footer_viewport = FooterViewport::default();
            self.footer_trace = FooterFramePaintTrace::default();
        }
        if self
            .shadow
            .as_ref()
            .is_none_or(|grid| grid.rows() != rows || grid.cols() != cols)
        {
            self.shadow = Some(Grid::new(cols, rows).map_err(|error| error.to_string())?);
        }
        Ok(())
    }

    pub(crate) fn open_full_transcript(&mut self, output: &dyn TerminalOutput) -> Result<(), String> {
        self.full_transcript
            .open(output, &mut self.transcript, &mut self.metrics)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn close_full_transcript(&mut self, output: &dyn TerminalOutput) -> Result<(), String> {
        self.full_transcript
            .close(output, &mut self.transcript, &mut self.metrics)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn set_full_transcript_depth(&mut self, depth: trogonai_harness_output::Depth) {
        self.full_transcript.set_depth(&mut self.transcript, depth);
    }

    pub(crate) fn scroll_full_transcript(&mut self, direction: MouseWheel, step: ScrollStep) {
        FullTranscriptSurface::scroll(&mut self.transcript, direction, step);
    }

    /// Paints the full-transcript screen when it is open.
    ///
    /// Returns whether it is open, in which case the inline frame must not be
    /// painted. A prompt that needs an answer closes it first, because nobody
    /// can answer what the screen hides.
    fn flush_full_transcript(&mut self, output: &dyn TerminalOutput, prompt_waiting: bool) -> Result<bool, String> {
        if self.full_transcript.is_open() && prompt_waiting {
            self.close_full_transcript(output)?;
            return Ok(false);
        }
        self.full_transcript
            .paint(output, &mut self.transcript, &mut self.metrics)
            .map_err(|error| format!("full transcript: {error}"))
    }

    pub(crate) fn flush(
        &mut self,
        size: Option<(u16, u16)>,
        context: &RenderContext<'_>,
        approval: Option<trogonai_harness_permissions::approval_prompt::Projection<'_, 'static>>,
    ) -> Result<FrameFlush, String> {
        if !self.active {
            return Ok(FrameFlush::Skipped);
        }
        match size {
            Some((rows, cols))
                if cols > 0 && Layout::from_size(rows, cols, trogonai_harness_core::app::FOOTER_ROWS).is_ok() =>
            {
                if self.transcript.terminal_dimensions_invalid {
                    self.shadow = None;
                    self.transcript.committed_frame_layout = CommittedLayoutSnapshot::default();
                    self.transcript.terminal_reset_pending = true;
                    self.footer_viewport = FooterViewport::default();
                    self.footer_trace = FooterFramePaintTrace::default();
                }
                self.geometry(rows, cols)?;
                self.transcript.terminal_dimensions_invalid = false;
            }
            _ => {
                self.transcript.terminal_dimensions_invalid = true;
                self.transcript.render_requests.request(Reason::Resize);
            }
        }
        if !self.transcript.terminal_dimensions_invalid
            && self.flush_full_transcript(&WasiTerminalOutput, approval.is_some() || context.question.is_some())?
        {
            return Ok(FrameFlush::Skipped);
        }
        let geometry = FrameGeometry {
            dimensions_valid: !self.transcript.terminal_dimensions_invalid,
            rows: self.transcript.layout.rows(),
            cols: self.transcript.layout.cols(),
        };
        let context = &self.with_status(context);
        let mut requests = std::mem::take(&mut self.transcript.render_requests);
        let result = AppRenderRuntime::new(&mut requests)
            .flush_requested_frame(
                geometry,
                0,
                &mut RetainedFrameRenderer {
                    output: &WasiTerminalOutput,
                    transcript: &mut self.transcript,
                    shadow: self.shadow.as_mut(),
                    metrics: &mut self.metrics,
                    footer_viewport: &mut self.footer_viewport,
                    footer_trace: &mut self.footer_trace,
                    composer: SurfaceFooterComposerInput {
                        text: &self.composer,
                        cursor: self.cursor,
                        selection: self.selection,
                        ..Default::default()
                    },
                    context,
                    approval,
                    before_terminal_reset: &mut || {},
                },
            )
            .map_err(|error| format!("terminal frame failed: {error}"));
        let raised = std::mem::take(&mut self.transcript.render_requests);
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
            if raised.has_reason(reason) {
                requests.request(reason);
            }
        }
        for invalidation in raised.pending_invalidations().ranges() {
            requests.request_invalidation(*invalidation);
        }
        self.transcript.render_requests = requests;
        result
    }
}
