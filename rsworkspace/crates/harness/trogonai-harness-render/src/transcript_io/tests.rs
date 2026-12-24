use trogonai_harness_host::terminal_output::{CapturingTerminalOutput, TerminalFrameWriteError, TerminalOutputError};

use super::*;

#[derive(Default)]
struct Recording {
    bytes: Vec<u8>,
}

impl FrameRecorder for Recording {
    fn record_stdout(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }
}

struct PartialOutput;

impl TerminalOutput for PartialOutput {
    fn write_frame(&self, _: &[u8]) -> Result<(), TerminalFrameWriteError> {
        Err(TerminalFrameWriteError::new(
            2,
            TerminalOutputError::Failed("closed".to_owned()),
        ))
    }
}

fn layout(rows: u16, cols: u16) -> Layout {
    Layout::from_geometry(rows, cols, 21, 22, 23, 24, 24)
}

#[test]
fn write_frame_bytes_writes_the_frame_without_feeding_shadow() {
    let output = CapturingTerminalOutput::new();
    let mut recording = Recording::default();
    let mut metrics = Metrics::default();
    let mut shadow = Some(Grid::new(8, 4).expect("valid grid"));

    assert_eq!(
        write_frame_bytes(&output, &mut recording, &mut metrics, b"abc"),
        FrameSinkWriteResult::Complete
    );
    assert_eq!(output.written(), b"abc");
    assert_eq!(recording.bytes, b"abc");
    assert_eq!(metrics.ansi_bytes(), 3);
    assert_eq!(
        shadow.as_mut().expect("enabled").cell_at(1, 1).expect("cell").codepoint,
        ' '
    );
}

#[test]
fn standalone_presentation_bell_does_not_change_the_shadow_grid() {
    let output = CapturingTerminalOutput::new();
    let mut recording = Recording::default();
    let mut metrics = Metrics::default();
    let shadow = Grid::new(8, 4).expect("valid grid");

    assert_eq!(
        write_frame_bytes(&output, &mut recording, &mut metrics, b"\x07"),
        FrameSinkWriteResult::Complete
    );
    assert_eq!(output.written(), b"\x07");
    assert_eq!(shadow.cell_at(1, 1).expect("cell").codepoint, ' ');
}

#[test]
fn enable_shadow_vt_matches_trogonai_no_autowrap_terminal_mode() {
    let mut shadow = None;
    enable_shadow_vt(&mut shadow, layout(24, 80)).expect("valid shadow");
    let snapshot = shadow.as_ref().expect("enabled").render_snapshot().expect("renderable");
    assert!(!snapshot.modes().autowrap);
}

#[test]
fn zero_layout_dimensions_use_terminal_defaults() {
    let mut shadow = None;
    enable_shadow_vt(&mut shadow, layout(0, 0)).expect("valid defaults");
    let shadow = shadow.expect("enabled");
    assert_eq!((shadow.cols(), shadow.rows()), (80, 24));
}

#[test]
fn a_partial_frame_records_and_measures_only_the_accepted_prefix() {
    let mut recording = Recording::default();
    let mut metrics = Metrics::default();
    assert_eq!(
        write_frame_bytes(&PartialOutput, &mut recording, &mut metrics, b"frame"),
        FrameSinkWriteResult::Partial {
            accepted_bytes: 2,
            error: "this process's own terminal could not be written to: closed".to_owned(),
        }
    );
    assert_eq!(recording.bytes, b"fr");
    assert_eq!(metrics.ansi_bytes(), 2);
}

#[test]
fn disabling_the_shadow_drops_it_idempotently() {
    let mut shadow = Some(Grid::new(80, 24).expect("valid grid"));
    disable_shadow_vt(&mut shadow);
    disable_shadow_vt(&mut shadow);
    assert!(shadow.is_none());
}

#[test]
fn lifecycle_terminal_writer_updates_bytes_metrics_and_shadow() {
    let output = CapturingTerminalOutput::new();
    let mut recording = Recording::default();
    let mut metrics = Metrics::default();
    let mut shadow = Some(Grid::new(8, 4).expect("valid grid"));

    write_lifecycle_terminal_bytes(&output, &mut recording, &mut shadow, &mut metrics, b"x").expect("writes");
    assert_eq!(output.written(), b"x");
    assert_eq!(recording.bytes, b"x");
    assert_eq!(metrics.ansi_bytes(), 1);
    assert_eq!(
        shadow.as_mut().expect("enabled").cell_at(1, 1).expect("cell").codepoint,
        'x'
    );
}
