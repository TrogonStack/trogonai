//! Normal transcript frame output and shadow-terminal lifecycle.
//!
//! Terminal writes and recording are injected so rendering remains platform-independent and
//! process-global-free.

use trogonai_harness_host::terminal_output::{TerminalOutput, TerminalOutputError};
use trogonai_harness_terminal::engine::{Grid, InvalidGridSize};
use trogonai_harness_types::{Layout, Metrics};

use crate::terminal_diff::FrameSinkWriteResult;

/// Receives terminal bytes accepted for transcript recording.
pub trait FrameRecorder {
    /// Records the accepted prefix of one frame.
    fn record_stdout(&mut self, bytes: &[u8]);
}

impl<F> FrameRecorder for F
where
    F: FnMut(&[u8]),
{
    fn record_stdout(&mut self, bytes: &[u8]) {
        self(bytes);
    }
}

/// Enables the terminal shadow if it is not already present.
///
/// # Errors
///
/// Returns [`InvalidGridSize`] if the selected dimensions cannot form a grid.
pub fn enable_shadow_vt(shadow_vt: &mut Option<Grid>, layout: Layout) -> Result<(), InvalidGridSize> {
    if shadow_vt.is_some() {
        return Ok(());
    }
    let cols = if layout.cols() > 0 { layout.cols() } else { 80 };
    let rows = if layout.rows() > 0 { layout.rows() } else { 24 };
    let mut grid = Grid::new(cols, rows)?;
    grid.set_defer_sync_updates(false);
    grid.set_autowrap(false);
    *shadow_vt = Some(grid);
    Ok(())
}

/// Drops the terminal shadow, if one is enabled.
pub fn disable_shadow_vt(shadow_vt: &mut Option<Grid>) {
    *shadow_vt = None;
}

/// Writes one frame without feeding it into the terminal shadow.
pub fn write_frame_bytes(
    output: &dyn TerminalOutput,
    recorder: &mut dyn FrameRecorder,
    metrics: &mut Metrics,
    bytes: &[u8],
) -> FrameSinkWriteResult {
    match output.write_frame(bytes) {
        Ok(()) => record_complete_frame(recorder, metrics, bytes),
        Err(failure) => {
            let accepted_bytes = failure.accepted_bytes().min(bytes.len());
            record_partial_frame(recorder, metrics, &bytes[..accepted_bytes], failure.to_string())
        }
    }
}

fn record_partial_frame(
    recorder: &mut dyn FrameRecorder,
    metrics: &mut Metrics,
    accepted: &[u8],
    error: String,
) -> FrameSinkWriteResult {
    recorder.record_stdout(accepted);
    metrics.add_ansi_bytes(accepted.len());
    FrameSinkWriteResult::Partial {
        accepted_bytes: accepted.len(),
        error,
    }
}

fn record_complete_frame(
    recorder: &mut dyn FrameRecorder,
    metrics: &mut Metrics,
    bytes: &[u8],
) -> FrameSinkWriteResult {
    recorder.record_stdout(bytes);
    metrics.add_ansi_bytes(bytes.len());
    FrameSinkWriteResult::Complete
}

/// Writes lifecycle terminal bytes and feeds the shadow grid when one exists.
///
/// Unlike [`write_frame_bytes`], this path updates the shadow terminal so shutdown and alternate-screen transitions stay consistent with what the user sees.
///
/// # Errors
///
/// Returns [`TerminalOutputError`] when the terminal write fails.
pub fn write_lifecycle_terminal_bytes(
    output: &dyn TerminalOutput,
    recorder: &mut dyn FrameRecorder,
    shadow_vt: &mut Option<Grid>,
    metrics: &mut Metrics,
    bytes: &[u8],
) -> Result<(), TerminalOutputError> {
    output.write_frame(bytes).map_err(|failure| failure.error().clone())?;
    if let Some(grid) = shadow_vt.as_mut() {
        let _ = grid.feed(bytes);
    }
    recorder.record_stdout(bytes);
    metrics.add_ansi_bytes(bytes.len());
    Ok(())
}

#[cfg(test)]
mod tests;
