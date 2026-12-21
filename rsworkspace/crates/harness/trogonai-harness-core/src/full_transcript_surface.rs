//! The full-transcript screen a terminal host opens with Ctrl+O.
//!
//! Native and component terminals share this so that both give the full
//! transcript the alternate buffer the same way, paint it the same way, and
//! give the inline frame back the same way. Each host still decides when the
//! screen must close for something it alone can see, such as an approval.

use futures_util::FutureExt;
use thiserror::Error;
use trogonai_harness_agent::app_lifecycle::{
    self, AlternateScreenError, FullTranscriptPrimaryRestore as LifecycleRestore, InteractiveTerminalState,
    LifecycleShellHost,
};
use trogonai_harness_host::terminal_output::{TerminalOutput, TerminalOutputError};
use trogonai_harness_input::MouseWheel;
use trogonai_harness_output::Depth as TranscriptDepth;
use trogonai_harness_render::full_transcript_view;
use trogonai_harness_render::transcript_runtime::{
    FullTranscriptPrimaryRestore as RenderRestore, FullTranscriptScrollUnit, FullTranscriptViewportSnapshot,
    FullTranscriptWindowError, TranscriptRuntime,
};
use trogonai_harness_types::{Layout, Metrics};

use crate::input_full_transcript_runtime::ScrollStep;

/// Failure while painting the full-transcript screen.
#[derive(Debug, Error)]
pub enum FullTranscriptPaintError {
    /// The visible window could not be rendered from the transcript.
    #[error(transparent)]
    Window(#[from] FullTranscriptWindowError),
    /// Rendering waited on a reader, which a terminal tick cannot do.
    #[error("full transcript window waited on a reader")]
    Pending,
    /// The frame could not be written to the terminal.
    #[error(transparent)]
    Output(#[from] TerminalOutputError),
}

/// Who owns the alternate buffer, and what the full transcript last painted
/// there.
#[derive(Debug, Default)]
pub struct FullTranscriptSurface {
    terminal: InteractiveTerminalState,
    /// What the painted frame was made from. Building the projection walks the
    /// whole transcript, so a tick whose inputs match this paints nothing.
    painted: Option<PaintKey>,
}

/// Everything a full-transcript frame is drawn from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PaintKey {
    content_revision: u64,
    layout: Layout,
    viewport: FullTranscriptViewportSnapshot,
}

impl PaintKey {
    const fn of(transcript: &TranscriptRuntime) -> Self {
        Self {
            content_revision: transcript.full_transcript_content_revision,
            layout: transcript.layout,
            viewport: transcript.snapshot_full_transcript_viewport(),
        }
    }
}

impl FullTranscriptSurface {
    /// Whether the full transcript owns the alternate buffer.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.terminal.full_transcript_screen_active()
    }

    /// Enters the alternate buffer and presents the transcript at full depth.
    ///
    /// # Errors
    ///
    /// Returns [`AlternateScreenError`] when another screen owns the buffer or
    /// the switch could not be written.
    pub fn open(
        &mut self,
        output: &dyn TerminalOutput,
        transcript: &mut TranscriptRuntime,
        metrics: &mut Metrics,
    ) -> Result<(), AlternateScreenError> {
        self.painted = None;
        app_lifecycle::open_full_transcript(&mut self.terminal, &mut Shell { output, transcript }, metrics)
    }

    /// Leaves the alternate buffer and restores the inline transcript.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalOutputError`] when the switch could not be written.
    pub fn close(
        &mut self,
        output: &dyn TerminalOutput,
        transcript: &mut TranscriptRuntime,
        metrics: &mut Metrics,
    ) -> Result<(), TerminalOutputError> {
        self.painted = None;
        app_lifecycle::close_full_transcript(&mut self.terminal, &mut Shell { output, transcript }, metrics)
    }

    /// Changes depth while the screen stays open.
    pub fn set_depth(&mut self, transcript: &mut TranscriptRuntime, depth: TranscriptDepth) {
        self.painted = None;
        transcript.set_transcript_presentation_depth(depth);
    }

    /// Scrolls the open screen by a wheel step or a page.
    pub fn scroll(transcript: &mut TranscriptRuntime, direction: MouseWheel, step: ScrollStep) {
        let unit = match step {
            ScrollStep::Wheel => FullTranscriptScrollUnit::Wheel,
            ScrollStep::Page => FullTranscriptScrollUnit::Page,
        };
        transcript.scroll_full_transcript(direction, unit);
    }

    /// Makes the next [`Self::paint`] draw even if nothing it reads moved.
    pub fn invalidate(&mut self) {
        self.painted = None;
    }

    /// Paints the open screen when anything it is drawn from moved.
    ///
    /// Returns whether the screen is open. While it is, the inline frame must
    /// not be painted: it would land on the alternate buffer.
    ///
    /// # Errors
    ///
    /// Returns [`FullTranscriptPaintError`] when the window could not be
    /// rendered or written.
    pub fn paint(
        &mut self,
        output: &dyn TerminalOutput,
        transcript: &mut TranscriptRuntime,
        metrics: &mut Metrics,
    ) -> Result<bool, FullTranscriptPaintError> {
        if !self.is_open() {
            return Ok(false);
        }
        if self.painted == Some(PaintKey::of(transcript)) {
            return Ok(true);
        }
        let layout = transcript.layout;
        // Neither a child capability nor a replay store is passed, so nothing
        // the window reads can wait; the poll only guards that promise.
        let body = transcript
            .render_full_transcript_window(None, full_transcript_view::body_rows(layout))
            .now_or_never()
            .ok_or(FullTranscriptPaintError::Pending)??;
        let screen = full_transcript_view::compose_screen(&body, layout);
        output.write_frame(&screen).map_err(|failure| failure.error().clone())?;
        metrics.add_ansi_bytes(screen.len());
        // Choosing the window moved the remembered viewport, so the key is
        // taken afterwards; taken before, the next tick would paint again.
        self.painted = Some(PaintKey::of(transcript));
        Ok(true)
    }
}

/// The lifecycle's view of the shell while it opens or closes the screen.
///
/// Its writes go to the terminal and nowhere else. The frame shadow mirrors
/// the normal buffer, which the alternate screen leaves alone, so feeding it
/// these bytes would make the next inline frame diff against a screen that is
/// not there.
struct Shell<'a> {
    output: &'a dyn TerminalOutput,
    transcript: &'a mut TranscriptRuntime,
}

impl LifecycleShellHost for Shell<'_> {
    fn write_lifecycle_terminal_bytes(
        &mut self,
        metrics: &mut Metrics,
        bytes: &[u8],
    ) -> Result<(), TerminalOutputError> {
        self.output
            .write_frame(bytes)
            .map_err(|failure| failure.error().clone())?;
        metrics.add_ansi_bytes(bytes.len());
        Ok(())
    }

    fn layout(&self) -> Layout {
        self.transcript.layout
    }

    fn set_layout(&mut self, layout: Layout) {
        self.transcript.layout = layout;
    }

    fn cursor_row(&self) -> u16 {
        self.transcript.viewport.cursor_row
    }

    fn sync_updates_enabled(&self) -> bool {
        self.transcript.sync_updates_enabled
    }

    fn footer_has_frame(&self) -> bool {
        self.transcript.has_committed_frame
    }

    fn footer_geometry_top(&self) -> u16 {
        self.transcript.committed_frame_layout.footer_area.top
    }

    fn full_transcript_active(&self) -> bool {
        self.transcript.full_transcript_active()
    }

    fn set_transcript_presentation_depth(&mut self, depth: TranscriptDepth) -> Result<(), TerminalOutputError> {
        self.transcript.set_transcript_presentation_depth(depth);
        Ok(())
    }

    fn transcript_presentation_depth(&self) -> TranscriptDepth {
        self.transcript.transcript_presentation_depth()
    }

    fn full_transcript_primary_restore(&self) -> LifecycleRestore {
        match self.transcript.full_transcript_primary_restore() {
            RenderRestore::Changed => LifecycleRestore::Changed,
            RenderRestore::ChangedResized => LifecycleRestore::ChangedResized,
            RenderRestore::Exact => LifecycleRestore::Exact,
            RenderRestore::Resized => LifecycleRestore::Resized,
        }
    }

    fn retain_restored_primary_transcript(&mut self) {
        self.transcript.retain_restored_primary_transcript();
    }
}

#[cfg(test)]
#[path = "full_transcript_surface_tests.rs"]
mod tests;
