use super::*;

use trogonai_harness_host::memory::FixedClock;

fn parsed(json: &str) -> Value {
    serde_json::from_str(json).expect("the test frame is valid JSON")
}

#[test]
fn a_frame_is_read_as_the_one_thing_its_shape_says_it_is() {
    let response = parsed(r#"{"jsonrpc":"2.0","id":8,"result":{}}"#);
    let notification = parsed(r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#);
    let progress = parsed(
        r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":8,"progress":2,"total":4,"message":"half"}}"#,
    );
    let request = parsed(r#"{"jsonrpc":"2.0","id":9,"method":"sampling/createMessage","params":{}}"#);

    assert_eq!(
        classify_inbound(&response),
        Ok(Inbound::Response(ResponseId::Integer(8)))
    );
    assert_eq!(
        classify_inbound(&notification),
        Ok(Inbound::Notification("notifications/tools/list_changed"))
    );
    assert!(matches!(classify_inbound(&progress), Ok(Inbound::Progress(_))));
    assert!(matches!(
        classify_inbound(&request),
        Ok(Inbound::Request {
            method: "sampling/createMessage",
            ..
        })
    ));
}

#[test]
fn a_progress_report_keeps_every_number_the_server_put_in_it() {
    let frame = parsed(
        r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":42,"progress":1.5,"total":3,"message":"working"}}"#,
    );
    let Ok(Inbound::Progress(event)) = classify_inbound(&frame) else {
        panic!("the frame is a progress notification");
    };

    assert_eq!(event.token, ProgressToken::Integer(42));
    assert!((event.value.progress - 1.5).abs() < f64::EPSILON);
    assert_eq!(event.value.total, Some(3.0));
    assert_eq!(event.value.message.as_deref(), Some("working"));
}

#[test]
fn a_string_response_id_is_matched_and_a_progress_report_without_a_token_is_not() {
    let string_id = parsed(r#"{"jsonrpc":"2.0","id":"response","result":{}}"#);
    assert_eq!(
        classify_inbound(&string_id),
        Ok(Inbound::Response(ResponseId::Text("response")))
    );

    for json in [
        r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":1,"progress":"one"}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":1,"progress":1,"message":7}}"#,
    ] {
        assert_eq!(classify_inbound(&parsed(json)), Err(FrameError::InvalidProgress));
    }
}

#[test]
fn a_frame_that_is_not_a_response_envelope_is_not_taken_for_one() {
    for json in [
        r#"{"id":1,"result":{}}"#,
        r#"{"jsonrpc":"1.0","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{},"error":{"code":-1,"message":"ambiguous"}}"#,
    ] {
        assert_eq!(classify_inbound(&parsed(json)), Err(FrameError::InvalidJson));
    }
    assert_eq!(classify_inbound(&parsed("[]")), Err(FrameError::InvalidJson));
}

#[test]
fn a_response_id_no_request_could_have_been_given_is_refused() {
    let negative = parsed(r#"{"jsonrpc":"2.0","id":-1,"result":{}}"#);
    let object = parsed(r#"{"jsonrpc":"2.0","id":{},"result":{}}"#);

    assert_eq!(classify_inbound(&negative), Err(FrameError::UnsupportedResponseId));
    assert_eq!(classify_inbound(&object), Err(FrameError::UnsupportedResponseId));
}

#[test]
fn a_cancellation_nobody_can_match_stays_an_ordinary_notification() {
    let matched = parsed(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":4}}"#);
    let unmatched = parsed(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"four"}}"#);
    let bare = parsed(r#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#);

    assert_eq!(classify_inbound(&matched), Ok(Inbound::Cancelled(4)));
    assert_eq!(
        classify_inbound(&unmatched),
        Ok(Inbound::Notification("notifications/cancelled"))
    );
    assert_eq!(
        classify_inbound(&bare),
        Ok(Inbound::Notification("notifications/cancelled"))
    );
}

#[test]
fn a_cancellation_carries_the_request_id_and_a_reason_that_survives_its_quotes() {
    assert_eq!(
        build_cancellation(17, "user \"cancel\""),
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":17,"reason":"user \"cancel\""}}"#
    );
}
#[test]
fn a_request_that_reaches_the_pending_table_is_registered_and_not_yet_committed() {
    let mut readiness = RequestReadiness::new();
    assert_eq!(readiness.current(), Readiness::Spawned);
    assert_eq!(readiness.registered(), Err(RequestError::SubscriptionNotRegistered));

    readiness.mark_registered();
    assert_eq!(readiness.current(), Readiness::Registered);
    assert_eq!(readiness.registered(), Ok(()));
    assert_eq!(readiness.committed(), Err(RequestError::SubscriptionNotCommitted));

    readiness.mark_committed();
    assert_eq!(readiness.current(), Readiness::Committed);
    assert_eq!(readiness.registered(), Ok(()));
    assert_eq!(readiness.committed(), Ok(()));
}

#[test]
fn a_request_that_is_committed_keeps_that_answer_whatever_arrives_afterwards() {
    let mut readiness = RequestReadiness::new();
    readiness.mark_committed();
    readiness.mark_failed(RequestError::WriteInterrupted);
    readiness.mark_stopped();
    readiness.mark_registered();

    assert_eq!(readiness.current(), Readiness::Committed);
    assert_eq!(readiness.committed(), Ok(()));
}

#[test]
fn a_failed_request_hands_back_the_failure_it_was_given() {
    let mut readiness = RequestReadiness::new();
    readiness.mark_registered();
    readiness.mark_failed(RequestError::WriteInterrupted);

    assert_eq!(readiness.current(), Readiness::Failed);
    assert_eq!(readiness.registered(), Err(RequestError::WriteInterrupted));
    assert_eq!(readiness.committed(), Err(RequestError::WriteInterrupted));
}

#[test]
fn a_request_the_connection_stopped_under_reads_as_a_closed_connection() {
    let mut readiness = RequestReadiness::new();
    readiness.mark_registered();
    readiness.mark_stopped();

    assert_eq!(readiness.current(), Readiness::Stopped);
    assert_eq!(readiness.registered(), Err(RequestError::ConnectionClosed));
    assert_eq!(readiness.committed(), Err(RequestError::ConnectionClosed));
}

#[test]
fn a_failure_carries_the_name_the_callers_that_sort_failures_match_on() {
    assert_eq!(RequestError::ConnectionClosed.name(), "McpConnectionClosed");
    assert_eq!(RequestError::TimedOut.name(), "McpRequestTimedOut");
    assert_eq!(RequestError::Cancelled.name(), "Cancelled");
    assert_eq!(
        RequestError::from(FrameError::InvalidProgress).name(),
        "McpInvalidProgress"
    );
    assert!(crate::features::resources::stale_fallback_eligible(
        RequestError::ConnectionClosed.name()
    ));
    assert!(!crate::features::resources::stale_fallback_eligible(
        RequestError::TimedOut.name()
    ));
}
#[test]
fn a_request_under_a_gate_asks_the_gate_rather_than_the_deadline_it_started_with() {
    let clock = FixedClock::new();
    let deadline = Deadline::after(&clock, Duration::from_millis(100));
    let gate = DeadlineGate::init(1_000);
    clock.advance(Duration::from_millis(200));

    assert!(request_deadline_expired(&clock, deadline, None));
    assert!(!request_deadline_expired(&clock, deadline, Some(&gate)));

    clock.advance(Duration::from_millis(1_000));
    assert!(request_deadline_expired(&clock, deadline, Some(&gate)));
}
