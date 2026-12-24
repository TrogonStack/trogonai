use trogonai_harness_host::standard_output::{StandardOutput, StandardOutputError};

use super::*;

#[derive(Default)]
struct RecordingOutput {
    written: Vec<u8>,
}

#[async_trait::async_trait(?Send)]
impl StandardOutput for RecordingOutput {
    async fn write(&mut self, bytes: &[u8]) -> Result<(), StandardOutputError> {
        self.written.extend_from_slice(bytes);
        Ok(())
    }
}

#[test]
fn writing_a_control_frame_reports_its_exact_five_bytes_on_standard_error() {
    let mut output = RecordingOutput::default();
    futures_executor::block_on(write_control_fd(&mut output, ControlKind::ShellReady, 4_242))
        .expect("the recording seam never fails");
    assert_eq!([2, 0x92, 0x10, 0x00, 0x00], output.written.as_slice());
}

#[test]
fn control_kind_discriminants_match_the_contract() {
    assert_eq!(1, ControlKind::Prepared as u8);
    assert_eq!(2, ControlKind::ShellReady as u8);
    assert_eq!(3, ControlKind::CommandStarted as u8);
    assert_eq!(4, ControlKind::CommandExited as u8);
    assert_eq!(5, ControlKind::CommandSignal as u8);
    assert_eq!(6, ControlKind::StartupFailed as u8);
    assert_eq!(7, ControlKind::InvalidTerm as u8);
}

#[test]
fn startup_failure_discriminants_match_the_contract() {
    assert_eq!(1, StartupFailure::ShellUnavailable as u32);
    assert_eq!(2, StartupFailure::ProfileFailed as u32);
    assert_eq!(3, StartupFailure::ControlFailed as u32);
}

#[test]
fn marker_kind_discriminants_match_the_contract() {
    assert_eq!(1, MarkerKind::ShellReady as u8);
    assert_eq!(2, MarkerKind::CommandStarted as u8);
}

#[test]
fn a_control_frame_round_trips_through_its_exact_five_bytes() {
    let bytes = encode_control_frame(ControlKind::CommandStarted, 4_242);
    assert_eq!([3, 0x92, 0x10, 0x00, 0x00], bytes);
    assert_eq!(
        Ok(ControlFrame {
            kind: ControlKind::CommandStarted,
            value: 4_242,
        }),
        decode_control_frame(&bytes)
    );
}

#[test]
fn an_unrecognised_kind_byte_is_rejected() {
    let bytes = [0, 0, 0, 0, 0];
    assert_eq!(Err(InvalidControlFrameError), decode_control_frame(&bytes));
}

#[test]
fn a_frame_of_the_wrong_length_is_rejected() {
    assert_eq!(Err(InvalidControlFrameError), decode_control_frame(&[1, 0, 0]));
    assert_eq!(Err(InvalidControlFrameError), decode_control_frame(&[1, 0, 0, 0, 0, 0]));
}

#[test]
fn a_shell_ready_marker_advances_out_of_awaiting_shell_only() {
    assert_eq!(
        Some(ControlPhase::ShellReady),
        accept_marker_transition(ControlPhase::AwaitingShell, MarkerKind::ShellReady, true)
    );
    assert_eq!(
        None,
        accept_marker_transition(ControlPhase::ShellReady, MarkerKind::ShellReady, true)
    );
    assert_eq!(
        None,
        accept_marker_transition(ControlPhase::CommandStarted, MarkerKind::ShellReady, true)
    );
}

#[test]
fn a_command_started_marker_advances_out_of_shell_ready_only_with_a_queued_command() {
    assert_eq!(
        Some(ControlPhase::CommandStarted),
        accept_marker_transition(ControlPhase::ShellReady, MarkerKind::CommandStarted, true)
    );
    assert_eq!(
        None,
        accept_marker_transition(ControlPhase::ShellReady, MarkerKind::CommandStarted, false)
    );
    assert_eq!(
        None,
        accept_marker_transition(ControlPhase::AwaitingShell, MarkerKind::CommandStarted, true)
    );
}

#[test]
fn the_handshake_is_finished_at_command_started_regardless_of_a_queued_command() {
    assert!(control_finished(ControlPhase::CommandStarted, true));
    assert!(control_finished(ControlPhase::CommandStarted, false));
}

#[test]
fn the_handshake_is_finished_at_shell_ready_only_when_there_is_no_queued_command() {
    assert!(control_finished(ControlPhase::ShellReady, false));
    assert!(!control_finished(ControlPhase::ShellReady, true));
}

#[test]
fn the_handshake_is_never_finished_while_awaiting_the_shell() {
    assert!(!control_finished(ControlPhase::AwaitingShell, true));
    assert!(!control_finished(ControlPhase::AwaitingShell, false));
}
