use futures_executor::block_on;
use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_tooling::command_replay::Capture;

use super::*;

fn recording(bytes: &[u8]) -> Box<Capture> {
    let mut capture = Capture::new(1024, None);
    block_on(capture.append_accepted(Stream::Stdout, bytes));
    Box::new(capture)
}

#[test]
fn a_call_that_captured_nothing_leaves_nothing_to_answer_for() {
    let owned = ReplayOwnership::of(None);

    assert!(owned.is_handed_over());

    block_on(owned.settle());
}

#[test]
fn a_capture_nobody_has_taken_over_is_still_this_calls_to_delete() {
    let mut owned = ReplayOwnership::of(Some(recording(b"hi\n")));

    assert!(!owned.is_handed_over());
    assert!(owned.capture().is_some());

    block_on(owned.settle());
}

#[test]
fn a_capture_somebody_took_over_is_no_longer_this_calls_to_delete() {
    let mut owned = ReplayOwnership::of(Some(recording(b"hi\n")));

    owned.hand_over();

    assert!(owned.is_handed_over());

    block_on(owned.settle());
}
