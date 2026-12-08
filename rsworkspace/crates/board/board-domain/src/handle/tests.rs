use super::*;
use crate::board::{Permission, Permissions, Principal, PrincipalId};
use trogon_decider::testing::TestCase;

fn holder(principal: &str) -> HandleOwner {
    HandleOwner {
        board: "ops".into(),
        owner: Owner {
            principal: Principal::Person(PrincipalId::try_from(principal.to_owned()).unwrap()),
            github: None,
            profile: Some("helper".into()),
            delegated_cap: Some(Permissions::from([Permission::Read])),
            delegated_until: Some(42),
        },
    }
}

fn reserved(principal: &str, imported: bool) -> v1::HandleEvent {
    v1::HandleEvent {
        event: Some(HandleEventCase::Reserved(Box::new(v1::HandleReserved {
            owner: MessageField::some(owner_to_handle_proto(&holder(principal))),
            imported,
        }))),
    }
}

fn released(principal: &str) -> v1::HandleEvent {
    v1::HandleEvent {
        event: Some(HandleEventCase::Released(Box::new(v1::HandleReleased {
            owner: MessageField::some(owner_to_handle_proto(&holder(principal))),
        }))),
    }
}

fn reserve(principal: &str) -> ReserveHandle {
    ReserveHandle {
        handle: "h1".into(),
        holder: holder(principal),
        imported: false,
    }
}

fn release(principal: &str) -> ReleaseHandle {
    ReleaseHandle {
        handle: "h1".into(),
        holder: holder(principal),
    }
}

#[test]
fn reserve_claims_a_free_handle() {
    TestCase::<ReserveHandle>::new()
        .given_no_history()
        .when(reserve("alice"))
        .then([reserved("alice", false)]);
}

#[test]
fn reserve_by_the_same_owner_is_a_no_op() {
    TestCase::<ReserveHandle>::new()
        .given([reserved("alice", false)])
        .when(reserve("alice"))
        .then_error(HandleError::AlreadyHeld);
}

#[test]
fn reserve_by_a_different_owner_is_rejected() {
    TestCase::<ReserveHandle>::new()
        .given([reserved("alice", false)])
        .when(reserve("bob"))
        .then_error(HandleError::AlreadyReserved);
}

#[test]
fn reserve_records_an_import() {
    let mut command = reserve("alice");
    command.imported = true;
    TestCase::<ReserveHandle>::new()
        .given_no_history()
        .when(command)
        .then([reserved("alice", true)]);
}

#[test]
fn an_import_never_lands_on_existing_history() {
    let mut command = reserve("alice");
    command.imported = true;
    TestCase::<ReserveHandle>::new()
        .given([reserved("alice", true), released("alice")])
        .when(command)
        .then_error(HandleError::AlreadyImported);
}

#[test]
fn reserve_succeeds_after_release() {
    TestCase::<ReserveHandle>::new()
        .given([reserved("alice", false), released("alice")])
        .when(reserve("bob"))
        .then([reserved("bob", false)]);
}

#[test]
fn release_is_allowed_only_for_the_holder() {
    TestCase::<ReleaseHandle>::new()
        .given([reserved("alice", false)])
        .when(release("alice"))
        .then([released("alice")]);
    TestCase::<ReleaseHandle>::new()
        .given([reserved("alice", false)])
        .when(release("bob"))
        .then_error(HandleError::NotOwner);
}

#[test]
fn release_rejects_a_free_handle() {
    TestCase::<ReleaseHandle>::new()
        .given_no_history()
        .when(release("alice"))
        .then_error(HandleError::NotReserved);
    TestCase::<ReleaseHandle>::new()
        .given([reserved("alice", false), released("alice")])
        .when(release("alice"))
        .then_error(HandleError::NotReserved);
}

#[test]
fn evolve_rejects_a_second_holder() {
    let state = HandleState::default().evolve(&reserved("alice", false)).unwrap();

    assert_eq!(state.holder(), Some(&holder("alice")));
    assert_eq!(state.evolve(&reserved("bob", false)), Err(HandleError::AlreadyReserved));
}

#[test]
fn snapshot_round_trips_the_holder() {
    for state in [
        HandleState::default(),
        HandleState::default().evolve(&reserved("alice", false)).unwrap(),
    ] {
        let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
        let decoded = <HandleState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();
        assert_eq!(decoded, state);
    }
}
