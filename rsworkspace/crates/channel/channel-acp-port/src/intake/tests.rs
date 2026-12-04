use std::pin::pin;

use futures::FutureExt as _;

use super::Intake;

#[test]
fn an_intake_with_nothing_being_admitted_is_caught_up() {
    let intake = Intake::default();
    assert!(intake.caught_up().now_or_never().is_some());

    intake.received();
    intake.admitted();
    assert!(intake.caught_up().now_or_never().is_some());
}

#[test]
fn catching_up_waits_for_what_was_received_and_not_for_what_comes_meanwhile() {
    let intake = Intake::default();
    intake.received();
    intake.received();
    let mut caught_up = pin!(intake.caught_up());
    assert!(caught_up.as_mut().now_or_never().is_none());

    intake.received();
    intake.admitted();
    assert!(caught_up.as_mut().now_or_never().is_none());

    intake.admitted();
    assert!(caught_up.now_or_never().is_some());
}
