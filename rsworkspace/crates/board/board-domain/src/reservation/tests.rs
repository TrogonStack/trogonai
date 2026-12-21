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

fn released(owner: &str) -> v1::ReservationEvent {
    v1::ReservationEvent {
        event: Some(
            v1::Released {
                owner: owner.to_owned(),
            }
            .into(),
        ),
    }
}

fn release(owner: &str) -> ReleaseCommand {
    ReleaseCommand {
        key: "location".to_owned(),
        owner: owner.to_owned(),
        fingerprint: None,
    }
}

const FIRST: [u8; 32] = [1; 32];
const SECOND: [u8; 32] = [2; 32];

fn reserved_with(owner: &str, fingerprint: [u8; 32]) -> v1::ReservationEvent {
    v1::ReservationEvent {
        event: Some(
            v1::Reserved {
                owner: owner.to_owned(),
                fingerprint: Some(fingerprint.to_vec()),
            }
            .into(),
        ),
    }
}

fn shared(owner: &str) -> v1::ReservationEvent {
    v1::ReservationEvent {
        event: Some(
            v1::Shared {
                owner: owner.to_owned(),
            }
            .into(),
        ),
    }
}

fn release_with(owner: &str, fingerprint: [u8; 32]) -> ReleaseCommand {
    ReleaseCommand {
        fingerprint: Some(fingerprint),
        ..release(owner)
    }
}

fn share(owner: &str) -> ShareReservation<'_> {
    ShareReservation { key: "location", owner }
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

#[test]
fn the_owner_releases_the_key_and_another_owner_can_reserve_it() {
    TestCase::<ReleaseCommand>::new()
        .given([reserved("thr-1")])
        .when(release("thr-1"))
        .then([released("thr-1")]);
    TestCase::<ReservationCommand>::new()
        .given([reserved("thr-1"), released("thr-1")])
        .when(command("thr-2"))
        .then([reserved("thr-2")]);
}

#[test]
fn only_the_holder_can_release() {
    TestCase::<ReleaseCommand>::new()
        .given([reserved("thr-1")])
        .when(release("thr-2"))
        .then_error(ReservationError::AlreadyReserved {
            owner: "thr-1".to_owned(),
        });
    TestCase::<ReleaseCommand>::new()
        .given_no_history()
        .when(release("thr-1"))
        .then_error(ReservationError::NotHeld);
}

#[test]
fn a_release_by_a_non_holder_is_not_a_valid_history() {
    assert_eq!(
        ReservationState::default().evolve(&released("thr-1")).unwrap_err(),
        ReservationError::Invalid
    );
    assert_eq!(
        ReservationState::default()
            .evolve(&reserved("thr-1"))
            .unwrap()
            .evolve(&released("thr-2"))
            .unwrap_err(),
        ReservationError::Invalid
    );
}

#[test]
fn a_fingerprinted_release_lands_while_the_key_keeps_that_fingerprint() {
    TestCase::<ReleaseCommand>::new()
        .given([reserved_with("thr-1", FIRST)])
        .when(release_with("thr-1", FIRST))
        .then([released("thr-1")]);
    TestCase::<ReleaseCommand>::new()
        .given([reserved_with("thr-1", FIRST)])
        .when(release_with("thr-1", SECOND))
        .then_error(ReservationError::Shared);
}

#[test]
fn a_shared_key_refuses_a_fingerprinted_release_but_not_a_plain_one() {
    TestCase::<ReleaseCommand>::new()
        .given([reserved_with("thr-1", FIRST), shared("thr-1")])
        .when(release_with("thr-1", FIRST))
        .then_error(ReservationError::Shared);
    TestCase::<ReleaseCommand>::new()
        .given([reserved_with("thr-1", FIRST), shared("thr-1")])
        .when(release("thr-1"))
        .then([released("thr-1")]);
}

#[test]
fn the_same_owner_shares_a_fingerprinted_key_once() {
    let (state, events) = evaluate_decision(
        ReservationState::default()
            .evolve(&reserved_with("thr-1", FIRST))
            .unwrap(),
        &share("thr-1"),
    )
    .unwrap();
    assert_eq!(events.into_vec(), vec![shared("thr-1")]);
    assert_eq!(state.owner(), Some("thr-1"));
    assert_eq!(state.0.fingerprint, None);

    TestCase::<ShareReservation<'_>>::new()
        .given([reserved_with("thr-1", FIRST), shared("thr-1")])
        .when(share("thr-1"))
        .then_error(ReservationError::AlreadyHeld);
    TestCase::<ShareReservation<'_>>::new()
        .given([reserved("thr-1")])
        .when(share("thr-1"))
        .then_error(ReservationError::AlreadyHeld);
}

#[test]
fn only_the_owner_shares_a_held_key() {
    TestCase::<ShareReservation<'_>>::new()
        .given([reserved_with("thr-1", FIRST)])
        .when(share("thr-2"))
        .then_error(ReservationError::AlreadyReserved {
            owner: "thr-1".to_owned(),
        });
    TestCase::<ShareReservation<'_>>::new()
        .given([reserved_with("thr-1", FIRST), released("thr-1")])
        .when(share("thr-1"))
        .then_error(ReservationError::NotHeld);
}

#[test]
fn a_shared_event_needs_its_owner_and_a_fingerprint() {
    assert_eq!(
        ReservationState::default().evolve(&shared("thr-1")).unwrap_err(),
        ReservationError::Invalid
    );
    assert_eq!(
        ReservationState::default()
            .evolve(&reserved("thr-1"))
            .unwrap()
            .evolve(&shared("thr-1"))
            .unwrap_err(),
        ReservationError::Invalid
    );
    assert_eq!(
        ReservationState::default()
            .evolve(&reserved_with("thr-1", FIRST))
            .unwrap()
            .evolve(&shared("thr-2"))
            .unwrap_err(),
        ReservationError::Invalid
    );
}
