use trogon_decider::{evaluate_decision, testing::TestCase};
use trogonai_board_coordination_proto::reservations::v1;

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
    let (state, events) = evaluate_decision(ReservationState::default(), &command("thr_1")).unwrap();

    assert_eq!(events.into_vec(), vec![reserved("thr_1")]);
    assert_eq!(state.owner(), Some("thr_1"));
}

#[test]
fn the_same_owner_reserving_again_emits_nothing() {
    TestCase::<ReservationCommand>::new()
        .given([reserved("thr_1")])
        .when(command("thr_1"))
        .then_error(ReservationError::AlreadyHeld);
}

#[test]
fn a_different_owner_is_rejected_with_the_holder() {
    TestCase::<ReservationCommand>::new()
        .given([reserved("thr_1")])
        .when(command("thr_2"))
        .then_error(ReservationError::AlreadyReserved {
            owner: "thr_1".to_owned(),
        });
}

#[test]
fn a_second_reserved_event_is_not_a_valid_history() {
    assert_eq!(
        ReservationState::default()
            .evolve(&reserved("thr_1"))
            .unwrap()
            .evolve(&reserved("thr_2"))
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
        .given([reserved("thr_1")])
        .when(release("thr_1"))
        .then([released("thr_1")]);
    TestCase::<ReservationCommand>::new()
        .given([reserved("thr_1"), released("thr_1")])
        .when(command("thr_2"))
        .then([reserved("thr_2")]);
}

#[test]
fn only_the_holder_can_release() {
    TestCase::<ReleaseCommand>::new()
        .given([reserved("thr_1")])
        .when(release("thr_2"))
        .then_error(ReservationError::AlreadyReserved {
            owner: "thr_1".to_owned(),
        });
    TestCase::<ReleaseCommand>::new()
        .given_no_history()
        .when(release("thr_1"))
        .then_error(ReservationError::NotHeld);
}

#[test]
fn a_release_by_a_non_holder_is_not_a_valid_history() {
    assert_eq!(
        ReservationState::default().evolve(&released("thr_1")).unwrap_err(),
        ReservationError::Invalid
    );
    assert_eq!(
        ReservationState::default()
            .evolve(&reserved("thr_1"))
            .unwrap()
            .evolve(&released("thr_2"))
            .unwrap_err(),
        ReservationError::Invalid
    );
}

#[test]
fn a_fingerprinted_release_lands_while_the_key_keeps_that_fingerprint() {
    TestCase::<ReleaseCommand>::new()
        .given([reserved_with("thr_1", FIRST)])
        .when(release_with("thr_1", FIRST))
        .then([released("thr_1")]);
    TestCase::<ReleaseCommand>::new()
        .given([reserved_with("thr_1", FIRST)])
        .when(release_with("thr_1", SECOND))
        .then_error(ReservationError::Shared);
}

#[test]
fn a_shared_key_refuses_a_fingerprinted_release_but_not_a_plain_one() {
    TestCase::<ReleaseCommand>::new()
        .given([reserved_with("thr_1", FIRST), shared("thr_1")])
        .when(release_with("thr_1", FIRST))
        .then_error(ReservationError::Shared);
    TestCase::<ReleaseCommand>::new()
        .given([reserved_with("thr_1", FIRST), shared("thr_1")])
        .when(release("thr_1"))
        .then([released("thr_1")]);
}

#[test]
fn the_same_owner_shares_a_fingerprinted_key_once() {
    let (state, events) = evaluate_decision(
        ReservationState::default()
            .evolve(&reserved_with("thr_1", FIRST))
            .unwrap(),
        &share("thr_1"),
    )
    .unwrap();
    assert_eq!(events.into_vec(), vec![shared("thr_1")]);
    assert_eq!(state.owner(), Some("thr_1"));
    assert_eq!(state.0.fingerprint, None);

    TestCase::<ShareReservation<'_>>::new()
        .given([reserved_with("thr_1", FIRST), shared("thr_1")])
        .when(share("thr_1"))
        .then_error(ReservationError::AlreadyHeld);
    TestCase::<ShareReservation<'_>>::new()
        .given([reserved("thr_1")])
        .when(share("thr_1"))
        .then_error(ReservationError::AlreadyHeld);
}

#[test]
fn only_the_owner_shares_a_held_key() {
    TestCase::<ShareReservation<'_>>::new()
        .given([reserved_with("thr_1", FIRST)])
        .when(share("thr_2"))
        .then_error(ReservationError::AlreadyReserved {
            owner: "thr_1".to_owned(),
        });
    TestCase::<ShareReservation<'_>>::new()
        .given([reserved_with("thr_1", FIRST), released("thr_1")])
        .when(share("thr_1"))
        .then_error(ReservationError::NotHeld);
}

#[test]
fn a_shared_event_needs_its_owner_and_a_fingerprint() {
    assert_eq!(
        ReservationState::default().evolve(&shared("thr_1")).unwrap_err(),
        ReservationError::Invalid
    );
    assert_eq!(
        ReservationState::default()
            .evolve(&reserved("thr_1"))
            .unwrap()
            .evolve(&shared("thr_1"))
            .unwrap_err(),
        ReservationError::Invalid
    );
    assert_eq!(
        ReservationState::default()
            .evolve(&reserved_with("thr_1", FIRST))
            .unwrap()
            .evolve(&shared("thr_2"))
            .unwrap_err(),
        ReservationError::Invalid
    );
}

#[test]
fn malformed_fingerprints_are_rejected_on_replay_and_restore() {
    let malformed = v1::Reserved {
        owner: "owner".into(),
        fingerprint: Some(vec![1; 31]),
    };
    let snapshot = state_v1::ReservationStateSnapshot {
        owner: Some(malformed.owner.clone()),
        fingerprint: malformed.fingerprint.clone(),
        ..Default::default()
    };
    assert_eq!(ReservationState::try_from(snapshot), Err(ReservationError::Invalid));
    assert_eq!(
        ReservationState::default().evolve(&v1::ReservationEvent {
            event: Some(malformed.into())
        }),
        Err(ReservationError::Invalid)
    );
}

#[test]
fn a_provisional_transfer_cannot_also_be_settled_for_another_owner() {
    let claim = v1::TransferClaim {
        transfer_id: "transfer".into(),
        owner: "owner".into(),
    };
    let wrong = v1::TransferClaimSettled {
        claim: v1::TransferClaim {
            owner: "other".into(),
            ..claim.clone()
        }
        .into(),
        accepted: false,
    };
    let mut snapshot = state_v1::ReservationStateSnapshot {
        provisional: claim.into(),
        ..Default::default()
    };
    let active = ReservationState::try_from(snapshot.clone()).unwrap();
    snapshot.settled.push(wrong.clone());
    assert_eq!(ReservationState::try_from(snapshot), Err(ReservationError::Invalid));
    assert_eq!(
        active.evolve(&v1::ReservationEvent {
            event: Some(wrong.into())
        }),
        Err(ReservationError::Invalid)
    );
}
