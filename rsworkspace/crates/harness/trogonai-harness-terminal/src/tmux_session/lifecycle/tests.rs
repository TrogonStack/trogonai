use super::*;

#[test]
fn a_frame_encodes_as_a_one_byte_kind_and_a_little_endian_value() {
    assert_eq!(
        [3u8, 42, 0, 0, 0],
        encode_lifecycle_frame(LifecycleKind::CommandStarted, 42)
    );
}

#[test]
fn a_command_cannot_exit_in_a_shell_that_never_became_ready() {
    for kind in [LifecycleKind::CommandExited, LifecycleKind::CommandSignal] {
        let mut history = encode_lifecycle_frame(LifecycleKind::Prepared, 0).to_vec();
        history.extend_from_slice(&encode_lifecycle_frame(kind, 0));
        assert_eq!(Err(MalformedTmuxLifecycleError), decode_lifecycle_frames(&history));
    }
}

#[test]
fn a_launch_that_never_reached_a_shell_may_end_straight_after_prepared() {
    for kind in [LifecycleKind::StartupFailed, LifecycleKind::InvalidTerm] {
        let mut history = encode_lifecycle_frame(LifecycleKind::Prepared, 0).to_vec();
        history.extend_from_slice(&encode_lifecycle_frame(kind, 0));
        assert!(decode_lifecycle_frames(&history).is_ok());
    }
}

#[test]
fn lifecycle_kind_and_marker_kind_carry_their_contract_discriminants() {
    assert_eq!(1, LifecycleKind::Prepared as u8);
    assert_eq!(2, LifecycleKind::ShellReady as u8);
    assert_eq!(3, LifecycleKind::CommandStarted as u8);
    assert_eq!(4, LifecycleKind::CommandExited as u8);
    assert_eq!(5, LifecycleKind::CommandSignal as u8);
    assert_eq!(6, LifecycleKind::StartupFailed as u8);
    assert_eq!(7, LifecycleKind::InvalidTerm as u8);
    assert_eq!(1, MarkerKind::ShellReady as u8);
    assert_eq!(2, MarkerKind::CommandStarted as u8);
}

#[test]
fn a_frame_fits_only_while_the_history_stays_within_the_byte_bound() {
    assert!(lifecycle_append_fits(
        super::super::MAX_LIFECYCLE_BYTES - LIFECYCLE_FRAME_BYTES
    ));
    assert!(!lifecycle_append_fits(
        super::super::MAX_LIFECYCLE_BYTES - LIFECYCLE_FRAME_BYTES + 1
    ));
}

#[test]
fn lifecycle_parser_rejects_partial_and_reordered_control_history() {
    assert_eq!(Err(MalformedTmuxLifecycleError), decode_lifecycle_frames(&[1, 0, 0, 0]));

    let mut history = Vec::new();
    history.extend(encode_lifecycle_frame(LifecycleKind::Prepared, 0));
    history.extend(encode_lifecycle_frame(LifecycleKind::ShellReady, 42));
    let frames = decode_lifecycle_frames(&history).expect("well-formed history");
    assert_eq!(2, frames.len());
    assert_eq!(
        LifecycleFrame {
            kind: LifecycleKind::ShellReady,
            value: 42
        },
        frames[1]
    );

    let mut reordered = Vec::new();
    reordered.extend(encode_lifecycle_frame(LifecycleKind::Prepared, 0));
    reordered.extend(encode_lifecycle_frame(LifecycleKind::CommandStarted, 42));
    assert_eq!(Err(MalformedTmuxLifecycleError), decode_lifecycle_frames(&reordered));
}

#[test]
fn a_terminal_frame_must_be_the_last_frame_in_the_history() {
    let mut history = Vec::new();
    history.extend(encode_lifecycle_frame(LifecycleKind::Prepared, 0));
    history.extend(encode_lifecycle_frame(LifecycleKind::StartupFailed, 0));
    history.extend(encode_lifecycle_frame(LifecycleKind::ShellReady, 0));
    assert_eq!(Err(MalformedTmuxLifecycleError), decode_lifecycle_frames(&history));
}

#[test]
fn a_history_not_starting_with_prepared_is_malformed() {
    let frame = encode_lifecycle_frame(LifecycleKind::ShellReady, 0);
    assert_eq!(Err(MalformedTmuxLifecycleError), decode_lifecycle_frames(&frame));
}
