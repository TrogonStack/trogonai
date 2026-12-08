use trogon_decider::{evaluate_decision, testing::TestCase};
use trogonai_proto::board::reservations::v1;

use super::*;

fn command(owner: &str) -> ReservationCommand {
    ReservationCommand {
        key: "location".to_owned(),
        owner: owner.to_owned(),
        fingerprint: None,
    }
}

fn reserved(owner: &str) -> v1::ReservationEvent {
    v1::ReservationEvent {
        event: Some(
            v1::Reserved {
                owner: owner.to_owned(),
                fingerprint: None,
            }
            .into(),
        ),
    }
}

#[test]
fn the_first_owner_reserves_the_key() {
    let (state, events) = evaluate_decision(ReservationState::default(), &command("thr-1")).unwrap();

    assert_eq!(events.into_vec(), vec![reserved("thr-1")]);
    assert_eq!(state.owner(), Some("thr-1"));
}

#[test]
fn the_same_owner_reserving_again_emits_nothing() {
    TestCase::<ReservationCommand>::new()
        .given([reserved("thr-1")])
        .when(command("thr-1"))
        .then_error(ReservationError::AlreadyHeld);
}

#[test]
fn a_different_owner_is_rejected_with_the_holder() {
    TestCase::<ReservationCommand>::new()
        .given([reserved("thr-1")])
        .when(command("thr-2"))
        .then_error(ReservationError::AlreadyReserved {
            owner: "thr-1".to_owned(),
        });
}

#[test]
fn a_second_reserved_event_is_not_a_valid_history() {
    assert_eq!(
        ReservationState::default()
            .evolve(&reserved("thr-1"))
            .unwrap()
            .evolve(&reserved("thr-2"))
            .unwrap_err(),
        ReservationError::Invalid
    );
    assert_eq!(
        ReservationState::default()
            .evolve(&v1::ReservationEvent::default())
            .unwrap_err(),
        ReservationError::Invalid
    );
}
