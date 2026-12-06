//! Lifecycle terminal writes with optional shadow feeding.

use trogonai_harness_host::terminal_output::{TerminalOutput, TerminalOutputError};
use trogonai_harness_terminal::engine::{Grid, InvalidGridSize};
use trogonai_harness_types::{Layout, Metrics};

/// Receives terminal bytes accepted for session recording.
pub trait LifecycleFrameRecorder {
    /// Records the accepted bytes from one lifecycle write.
    fn record_stdout(&mut self, bytes: &[u8]);
}

impl<F> LifecycleFrameRecorder for F
where
    F: FnMut(&[u8]),
{
    fn record_stdout(&mut self, bytes: &[u8]) {
        self(bytes);
    }
}

/// Writes lifecycle terminal bytes and feeds the shadow grid when one exists.
///
/// # Errors
///
/// Returns [`TerminalOutputError`] when the terminal write fails.
pub fn write_lifecycle_terminal_bytes(
    output: &dyn TerminalOutput,
    recorder: &mut dyn LifecycleFrameRecorder,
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
