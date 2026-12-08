use super::*;
use trogon_decider::testing::TestCase;

fn binding(thread: &str) -> RequestBinding {
    RequestBinding {
        thread: thread.into(),
        reply: Some("msg-1".into()),
        fingerprint: [7; 32],
    }
}

fn bound(thread: &str, imported: bool) -> v1::RequestEvent {
    let mut bound = binding_to_proto(&binding(thread));
    bound.imported = imported;
    v1::RequestEvent {
        event: Some(RequestEventCase::Bound(Box::new(bound))),
    }
}

fn bind(thread: &str, imported: bool) -> BindRequest {
    BindRequest {
        key: "k1".into(),
        binding: binding(thread),
        imported,
    }
}

#[test]
fn the_first_request_binds_the_key() {
    TestCase::<BindRequest>::new()
        .given_no_history()
        .when(bind("thr-1", false))
        .then([bound("thr-1", false)]);
}

#[test]
fn a_bound_key_never_moves() {
    TestCase::<BindRequest>::new()
        .given([bound("thr-1", false)])
        .when(bind("thr-2", false))
        .then_error(RequestBindingError::AlreadyBound);
}

#[test]
fn an_import_lands_only_on_an_empty_stream() {
    TestCase::<BindRequest>::new()
        .given_no_history()
        .when(bind("thr-1", true))
        .then([bound("thr-1", true)]);
    TestCase::<BindRequest>::new()
        .given([bound("thr-1", false)])
        .when(bind("thr-1", true))
        .then_error(RequestBindingError::AlreadyBound);
}

#[test]
fn evolve_rejects_a_malformed_fingerprint() {
    let mut event = binding_to_proto(&binding("thr-1"));
    event.fingerprint = vec![1, 2];
    let event = v1::RequestEvent {
        event: Some(RequestEventCase::Bound(Box::new(event))),
    };
    assert_eq!(
        RequestBindingState::default().evolve(&event),
        Err(RequestBindingError::Invalid("request fingerprint"))
    );
}

#[test]
fn snapshot_round_trips_the_binding() {
    for state in [
        RequestBindingState::default(),
        RequestBindingState::default().evolve(&bound("thr-1", false)).unwrap(),
    ] {
        let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
        let decoded =
            <RequestBindingState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();
        assert_eq!(decoded, state);
    }
}
