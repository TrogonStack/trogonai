use super::*;
use trogon_decider_testing::TestCase;

fn binding(thread: &str) -> RequestBinding {
    RequestBinding {
        thread: thread.into(),
        reply: Some("msg_1".into()),
        fingerprint: [7; 32],
    }
}

fn bound(thread: &str) -> v1::RequestEvent {
    v1::RequestEvent {
        event: Some(RequestEventCase::Bound(Box::new(binding_to_proto(&binding(thread))))),
    }
}

fn bind(thread: &str) -> BindRequest {
    BindRequest {
        key: "k1".into(),
        binding: binding(thread),
    }
}

#[test]
fn the_first_request_binds_the_key() {
    TestCase::<BindRequest>::new()
        .given_no_history()
        .when(bind("thr_1"))
        .then([bound("thr_1")]);
}

#[test]
fn a_bound_key_never_moves() {
    TestCase::<BindRequest>::new()
        .given([bound("thr_1")])
        .when(bind("thr_2"))
        .then_terminal(RequestBindingTerminalReason::Bound);
}

#[test]
fn a_retry_returns_the_original_binding_without_copying_its_strings() {
    let state = RequestBindingState::default().evolve(&bound("thr_1")).unwrap();
    let original = state.binding().unwrap();
    let thread = original.thread.as_ptr();
    let reply = original.reply.as_ref().unwrap().as_ptr();
    let Err(trogon_decider::DecisionError::Terminal {
        state,
        reason: RequestBindingTerminalReason::Bound,
    }) = trogon_decider_testing::evaluate_decision(state, &bind("thr_2"))
    else {
        panic!("expected the first request binding");
    };

    let winner = state.into_binding().unwrap();
    assert_eq!(winner, binding("thr_1"));
    assert_eq!(winner.thread.as_ptr(), thread);
    assert_eq!(winner.reply.as_ref().unwrap().as_ptr(), reply);
}

#[test]
fn replay_rejects_a_second_binding() {
    let state = RequestBindingState::default().evolve(&bound("thr_1")).unwrap();
    assert_eq!(state.evolve(&bound("thr_2")), Err(RequestBindingError::AlreadyBound));
}

#[test]
fn evolve_rejects_a_malformed_fingerprint() {
    let mut event = binding_to_proto(&binding("thr_1"));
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
        RequestBindingState::default().evolve(&bound("thr_1")).unwrap(),
    ] {
        let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
        let decoded =
            <RequestBindingState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();
        assert_eq!(decoded, state);
    }
}
