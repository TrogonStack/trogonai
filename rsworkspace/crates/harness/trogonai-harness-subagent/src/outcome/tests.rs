use super::*;

#[test]
fn an_invocation_that_is_not_an_operation_id_is_reported_under_its_digest() {
    let first = OperationId::for_invocation("bad id");
    let second = OperationId::for_invocation("bad id");
    assert_eq!(first, second);
    assert!(first.as_str().starts_with("call_"));
    assert!(OperationId::new(first.as_str().to_owned()).is_ok());
    assert_eq!(
        OperationId::for_invocation("q-call").as_str(),
        "q-call",
        "an identifier that is already an operation id is kept"
    );
}

#[test]
fn a_refusal_writes_the_whole_envelope() {
    let json = Outcome::refused("q-call", "invalid_enum", false).render();
    assert_eq!(
        json,
        concat!(
            "{\"ok\":false,\"operation_id\":\"q-call\",\"child_id\":null,",
            "\"status\":\"rejected\",\"error_code\":\"invalid_enum\",",
            "\"retryable\":false,\"requested\":null,\"cursor\":null}"
        )
    );
}

#[test]
fn a_reached_outcome_splices_what_was_requested() {
    let outcome = Outcome {
        operation_id: OperationId::new("z-call").expect("an operation id"),
        child_id: Some(SessionId::new("child-1").expect("a session id")),
        cursor: Some(Cursor {
            generation: 3,
            offset: 7,
        }),
        report: OutcomeReport::Reached {
            status: OutcomeStatus::Reached(OutcomeCode::Created),
            requested: "{\"outcome\":\"created\"}".to_owned(),
            verbatim: false,
        },
    };
    assert_eq!(
        outcome.render(),
        concat!(
            "{\"ok\":true,\"operation_id\":\"z-call\",\"child_id\":\"child-1\",",
            "\"status\":\"created\",\"error_code\":null,\"retryable\":false,",
            "\"requested\":{\"outcome\":\"created\"},\"cursor\":\"v1:3:7\"}"
        )
    );
}

#[test]
fn a_verbatim_reached_outcome_is_shown_with_no_envelope() {
    let outcome = Outcome {
        operation_id: OperationId::new("call-3").expect("an operation id"),
        child_id: None,
        cursor: None,
        report: OutcomeReport::Reached {
            status: OutcomeStatus::Reached(OutcomeCode::Created),
            requested: "{\"ok\":true,\"result\":\"child turn reporting in\",\"error_code\":null}".to_owned(),
            verbatim: true,
        },
    };
    assert_eq!(
        outcome.render(),
        "{\"ok\":true,\"result\":\"child turn reporting in\",\"error_code\":null}",
        "a verbatim outcome must be shown exactly as given, with no \
             operation_id/child_id/status/cursor envelope around it"
    );
}

#[test]
fn a_verbatim_refused_outcome_is_shown_with_no_envelope() {
    let outcome = Outcome::refused("call-4", "child_failed", false)
        .with_reason(Some("boom".to_owned()))
        .with_verbatim("{\"ok\":false,\"result\":\"boom\",\"error_code\":\"child_failed\"}".to_owned());
    assert_eq!(
        outcome.render(),
        "{\"ok\":false,\"result\":\"boom\",\"error_code\":\"child_failed\"}",
        "a verbatim refusal must be shown exactly as given, with no \
             operation_id/child_id/status/retryable/cursor envelope around it"
    );
}

#[test]
fn an_error_code_is_cut_to_what_will_be_written() {
    let code = ErrorCode::new("x".repeat(MAX_ERROR_CODE_BYTES + 10));
    assert_eq!(code.as_str().len(), MAX_ERROR_CODE_BYTES);
}

#[test]
fn a_status_is_written_the_way_the_thing_it_names_is() {
    assert_eq!(OutcomeStatus::Settled(State::Completed).label(), "completed");
    assert_eq!(OutcomeStatus::WaitTimedOut.label(), "wait_timed_out");
}

fn refusal_code(outcome: &Outcome) -> Option<(&str, bool)> {
    match &outcome.report {
        OutcomeReport::Refused { code, retryable, .. } => Some((code.as_str(), *retryable)),
        OutcomeReport::Reached { .. } => None,
    }
}

#[test]
fn a_rendered_success_is_shown_exactly_as_the_runtime_wrote_it() {
    let envelope = concat!(
        "{\"ok\":true,\"operation_id\":\"op-1\",",
        "\"child_id\":\"00000000-0000-4000-8000-000000000002\",",
        "\"status\":\"message_queued\",\"error_code\":null,\"retryable\":false,",
        "\"requested\":{\"outcome\":\"message_queued\",\"next\":\"wait\"},\"cursor\":null}"
    );
    let outcome = Outcome::from_rendered("inv-4", envelope);
    assert!(outcome.ok());
    assert_eq!(outcome.operation_id.as_str(), "op-1");
    assert_eq!(
        outcome.child_id,
        Some(SessionId::new("00000000-0000-4000-8000-000000000002").expect("a session id"))
    );
    assert_eq!(outcome.render(), envelope, "not wrapped again, not relabelled");
}

#[test]
fn a_rendered_success_without_ids_is_reported_under_its_invocation() {
    let outcome = Outcome::from_rendered("inv-5", r#"{"ok":true}"#);
    assert!(outcome.ok());
    assert!(outcome.child_id.is_none());
    assert_eq!(outcome.operation_id, OperationId::for_invocation("inv-5"));
}

#[test]
fn a_rendered_envelope_that_cannot_be_read_is_refused_as_retryable() {
    assert_eq!(
        refusal_code(&Outcome::from_rendered("inv-1", "{not json")),
        Some(("invalid_json", true))
    );
    assert_eq!(
        refusal_code(&Outcome::from_rendered("inv-2", r#"{"child_id":"x"}"#)),
        Some(("invalid_envelope", true))
    );
}

#[test]
fn a_rendered_refusal_keeps_its_code_retry_flag_and_reason() {
    assert_eq!(
        refusal_code(&Outcome::from_rendered("inv-6", r#"{"ok":false}"#)),
        Some(("host_failure", false))
    );
    assert_eq!(
        refusal_code(&Outcome::from_rendered(
            "inv-7",
            r#"{"ok":false,"error_code":"child_busy","retryable":true}"#
        )),
        Some(("child_busy", true))
    );
    let failed = Outcome::from_rendered(
        "inv-reason",
        r#"{"ok":false,"error_code":"child_failed","retryable":false,"result":"Subagent failed: boom."}"#,
    );
    assert!(failed.render().contains("Subagent failed: boom."));
}

#[test]
fn a_limit_refusal_keeps_its_guidance_through_the_envelope() {
    let envelope = crate::tool_host::limit_refusal(
        &OperationId::new("inv-cap").expect("an id"),
        None,
        ChildLimit::RunningChildren,
        1 << 16,
    );
    let outcome = Outcome::from_rendered("inv-cap", &envelope);
    assert_eq!(refusal_code(&outcome), Some(("too_many_running_children", false)));
    assert!(outcome.render().contains(ChildLimit::RunningChildren.guidance()));
}
