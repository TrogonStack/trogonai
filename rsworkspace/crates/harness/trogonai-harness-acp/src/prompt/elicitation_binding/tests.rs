use trogonai_harness_mcp::elicitation::{Operation, RequestState, Transition, Wire, decide_transition};

use super::*;

fn asked_by(server_name: &str) -> InputOrigin<'_> {
    InputOrigin {
        wire: Wire::Acp,
        server_name,
        operation: Operation::ToolsCall("search"),
        runtime_generation: 1,
        connection_generation: 2,
        client_generation: 3,
        catalog_generation: 4,
        request_generation: 5,
        auth_generation: 6,
        deadline_ms: 10_000,
        lifecycle_cancel_flag: None,
    }
}

fn scoped() -> (SessionId, ToolCallId) {
    (
        SessionId::new("r-session").expect("valid session id"),
        ToolCallId::new("q-call").expect("valid tool call id"),
    )
}

fn witnessed_as(origin: &InputOrigin<'_>) -> InputIdentityWitness {
    InputIdentityWitness {
        runtime_generation: origin.runtime_generation,
        connection_generation: origin.connection_generation,
        client_generation: origin.client_generation,
        catalog_generation: origin.catalog_generation,
        auth_generation: origin.auth_generation,
    }
}

#[test]
fn an_answer_arriving_into_an_unchanged_world_is_taken() {
    let origin = asked_by("docs");
    let (session_id, tool_call_id) = scoped();
    let scope = AcpElicitationScope::new(&session_id, &tool_call_id);
    let witness = witnessed_as(&origin);

    let transition = decide_transition(
        RequestState::Pending,
        &scope.expected(&origin),
        &scope.answered(&origin, Some(witness)),
        0,
        true,
    );

    assert_eq!(Transition::Consume, transition);
}

#[test]
fn without_a_witness_the_answer_still_matches_on_every_generation_it_carries() {
    let origin = asked_by("docs");
    let (session_id, tool_call_id) = scoped();
    let scope = AcpElicitationScope::new(&session_id, &tool_call_id);

    let expected = scope.expected(&origin);
    let answer = scope.answered(&origin, None);

    assert_eq!(expected.runtime_generation, answer.runtime_generation);
    assert_eq!(expected.connection_generation, answer.connection_generation);
    assert_eq!(expected.client_generation, answer.client_generation);
    assert_eq!(expected.catalog_generation, answer.catalog_generation);
    assert_eq!(expected.auth_generation, answer.auth_generation);
}

#[test]
fn an_answer_witnessed_by_a_replaced_connection_is_refused() {
    let origin = asked_by("docs");
    let (session_id, tool_call_id) = scoped();
    let scope = AcpElicitationScope::new(&session_id, &tool_call_id);
    let replaced = InputIdentityWitness {
        connection_generation: origin.connection_generation + 1,
        ..witnessed_as(&origin)
    };

    let transition = decide_transition(
        RequestState::Pending,
        &scope.expected(&origin),
        &scope.answered(&origin, Some(replaced)),
        0,
        true,
    );

    assert!(
        matches!(transition, Transition::Reject(_)),
        "an answer from a connection that is no longer the one that asked is not this \
             question's answer"
    );
}

#[test]
fn both_bindings_name_the_session_and_the_call_the_question_came_from() {
    let origin = asked_by("docs");
    let (session_id, tool_call_id) = scoped();
    let scope = AcpElicitationScope::new(&session_id, &tool_call_id);

    let expected = Scope::AcpSession {
        session_id: "r-session",
        tool_call_id: Some("q-call"),
    };
    assert_eq!(expected, scope.expected(&origin).scope);
    assert_eq!(expected, scope.answered(&origin, None).scope);
}

#[test]
fn only_the_expected_binding_carries_the_deadline_the_origin_set() {
    let origin = asked_by("docs");
    let (session_id, tool_call_id) = scoped();
    let scope = AcpElicitationScope::new(&session_id, &tool_call_id);

    assert_eq!(10_000, scope.expected(&origin).deadline_ms);
}

#[test]
fn an_answer_keeps_the_request_generation_of_the_question_not_of_the_witness() {
    let origin = asked_by("docs");
    let (session_id, tool_call_id) = scoped();
    let scope = AcpElicitationScope::new(&session_id, &tool_call_id);
    let witness = InputIdentityWitness {
        runtime_generation: 9,
        connection_generation: 9,
        client_generation: 9,
        catalog_generation: 9,
        auth_generation: 9,
    };

    let answer = scope.answered(&origin, Some(witness));

    assert_eq!(
        origin.request_generation, answer.request_generation,
        "the request is the one the question went out on, which no witness restates"
    );
    assert_eq!(9, answer.runtime_generation);
}
