use futures_executor::block_on;
use serde_json::json;

use super::*;

#[test]
fn begin_reserves_ids_up_to_capacity_then_refuses() {
    let table = OutboundRequests::new();
    let mut ids = Vec::new();
    for _ in 0..MAX_PENDING_OUTBOUND {
        ids.push(table.begin(OutboundKind::Permission).expect("room for it"));
    }
    assert_eq!(None, table.begin(OutboundKind::Permission));

    // Freeing one slot (by delivering it, which removes the entry once
    // awaited) makes room for another reservation.
    table.deliver(ids[0], Some(json!({})), None);
    assert_eq!(
        Some(OutboundResponse {
            result_json: Some(json!({})),
            error_json: None,
            cancelled: false,
        }),
        block_on(table.await_response(ids[0], OutboundKind::Permission))
    );
    assert!(table.begin(OutboundKind::Elicitation).is_some());
}

#[test]
fn await_response_rejects_an_unknown_id_or_the_wrong_kind() {
    let table = OutboundRequests::new();
    assert_eq!(None, block_on(table.await_response(1, OutboundKind::Permission)));

    let id = table.begin(OutboundKind::Permission).expect("room for it");
    assert_eq!(None, block_on(table.await_response(id, OutboundKind::Elicitation)));
}

#[test]
fn await_response_reads_an_answer_delivered_before_anyone_awaited_it() {
    let table = OutboundRequests::new();
    let id = table.begin(OutboundKind::Elicitation).expect("room for it");

    assert!(table.deliver(id, None, Some(json!({"code": -1}))));

    let response = block_on(table.await_response(id, OutboundKind::Elicitation));
    assert_eq!(
        Some(OutboundResponse {
            result_json: None,
            error_json: Some(json!({"code": -1})),
            cancelled: false,
        }),
        response
    );
}

#[test]
fn cancel_resolves_an_undelivered_wait_without_disturbing_an_answered_one() {
    let table = OutboundRequests::new();
    let answered = table.begin(OutboundKind::Permission).expect("room for it");
    let cancelled = table.begin(OutboundKind::Permission).expect("room for it");

    assert!(table.deliver(answered, Some(json!({})), None));
    table.cancel(answered);
    table.cancel(cancelled);

    assert_eq!(
        Some(OutboundResponse {
            result_json: Some(json!({})),
            error_json: None,
            cancelled: false,
        }),
        block_on(table.await_response(answered, OutboundKind::Permission))
    );
    assert_eq!(
        Some(OutboundResponse {
            result_json: None,
            error_json: None,
            cancelled: true,
        }),
        block_on(table.await_response(cancelled, OutboundKind::Permission))
    );
}

#[test]
fn cancel_all_resolves_every_undelivered_request() {
    let table = OutboundRequests::new();
    let a = table.begin(OutboundKind::Permission).expect("room for it");
    let b = table.begin(OutboundKind::Elicitation).expect("room for it");
    assert!(table.deliver(a, Some(json!({})), None));

    table.cancel_all();

    assert_eq!(
        Some(OutboundResponse {
            result_json: Some(json!({})),
            error_json: None,
            cancelled: false,
        }),
        block_on(table.await_response(a, OutboundKind::Permission))
    );
    assert_eq!(
        Some(OutboundResponse {
            result_json: None,
            error_json: None,
            cancelled: true,
        }),
        block_on(table.await_response(b, OutboundKind::Elicitation))
    );
}

#[test]
fn deliver_only_accepts_the_first_answer() {
    let table = OutboundRequests::new();
    let id = table.begin(OutboundKind::Permission).expect("room for it");
    assert!(table.deliver(id, Some(json!("first")), None));
    assert!(!table.deliver(id, Some(json!("second")), None));

    assert_eq!(
        Some(OutboundResponse {
            result_json: Some(json!("first")),
            error_json: None,
            cancelled: false,
        }),
        block_on(table.await_response(id, OutboundKind::Permission))
    );
}

#[test]
fn a_permission_question_with_no_answer_yet_is_none_of_the_three_client_answers() {
    let table = OutboundRequests::new();
    assert_eq!(
        PromptAnswer::Deny,
        block_on(table.await_permission_decision(1)),
        "an id nobody reserved can never be granted"
    );
}

#[test]
fn a_cancelled_permission_question_denies() {
    let table = OutboundRequests::new();
    let id = table.begin_permission_request().expect("room for it");
    table.cancel_permission_request(id);
    assert_eq!(PromptAnswer::Deny, block_on(table.await_permission_decision(id)));
}

#[test]
fn a_permission_answer_with_an_error_denies_even_with_no_result() {
    let table = OutboundRequests::new();
    let id = table.begin_permission_request().expect("room for it");
    table.deliver(id, None, Some(json!({"code": -32000})));
    assert_eq!(PromptAnswer::Deny, block_on(table.await_permission_decision(id)));
}

#[test]
fn a_permission_answer_parses_through_to_the_chosen_option() {
    let table = OutboundRequests::new();
    let id = table.begin_permission_request().expect("room for it");
    table.deliver(
        id,
        Some(json!({"outcome": {"outcome": "selected", "optionId": "allow_always"}})),
        None,
    );
    assert_eq!(PromptAnswer::Always, block_on(table.await_permission_decision(id)));
}

#[test]
fn an_unrecognized_permission_result_denies_rather_than_panicking() {
    let table = OutboundRequests::new();
    let id = table.begin_permission_request().expect("room for it");
    table.deliver(id, Some(json!({"outcome": "not an object"})), None);
    assert_eq!(PromptAnswer::Deny, block_on(table.await_permission_decision(id)));
}

fn response_message(id: RequestId, result: Option<serde_json::Value>) -> Message {
    Message {
        id: Some(id),
        method: String::new(),
        params: None,
        result,
        error: None,
    }
}

#[test]
fn a_client_response_delivers_to_the_matching_positive_integer_id() {
    let table = OutboundRequests::new();
    let id = table.begin(OutboundKind::Permission).expect("room for it");
    let msg = response_message(RequestId::Integer(id as i64), Some(json!({"ok": true})));

    assert!(table.deliver_client_response(&msg));
    assert_eq!(
        Some(OutboundResponse {
            result_json: Some(json!({"ok": true})),
            error_json: None,
            cancelled: false,
        }),
        block_on(table.await_response(id, OutboundKind::Permission))
    );
}

#[test]
fn a_client_response_with_no_id_a_text_id_or_a_non_positive_id_is_not_delivered() {
    let table = OutboundRequests::new();
    let id = table.begin(OutboundKind::Permission).expect("room for it");

    let mut no_id = response_message(RequestId::Integer(id as i64), Some(json!({})));
    no_id.id = None;
    assert!(!table.deliver_client_response(&no_id));

    assert!(!table.deliver_client_response(&response_message(
        RequestId::Text("not-a-number".to_string()),
        Some(json!({}))
    )));
    assert!(!table.deliver_client_response(&response_message(RequestId::Integer(0), Some(json!({})))));
    assert!(!table.deliver_client_response(&response_message(RequestId::Integer(-1), Some(json!({})))));

    // None of the rejected responses disturbed the still-pending request.
    assert!(table.deliver_client_response(&response_message(
        RequestId::Integer(id as i64),
        Some(json!({"finally": true}))
    )));
}
