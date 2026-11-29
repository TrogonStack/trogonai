use super::*;
use trogonai_harness_types::ToolName;
use trogonai_harness_types::chat::ToolCall;
use trogonai_harness_types::id::ToolCallId;

#[test]
fn a_verdict_cut_off_at_the_output_limit_is_read_as_garbled() {
    let completion = ProviderCompletion {
        tool_calls: vec![call(
            TOOL_NAME,
            r#"{"decision":"clear","rationale":"the human asked for it"}"#,
        )],
        finish_reason: Some(FinishReason::Length),
        ..ProviderCompletion::default()
    };
    assert_eq!(
        parse_completion(&completion),
        ParseOutcome::Invalid(InvalidReason::CompletionArgumentIntegrity)
    );
}

fn call(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("r-call").expect("a non-empty call id"),
        ToolName::new(name).expect("a non-empty tool name"),
        arguments_json.to_owned(),
    )
}

fn turn(content: Option<&str>, tool_calls: Vec<ToolCall>) -> ProviderCompletion {
    ProviderCompletion {
        content: content.map(str::to_owned),
        tool_calls,
        ..ProviderCompletion::default()
    }
}

#[test]
fn a_complete_answer_in_the_agreed_shape_is_read() {
    let outcome = parse_arguments(r#"{"decision":"clear","rationale":"Exact action matches the current request."}"#);
    let ParseOutcome::Valid(verdict) = outcome else {
        panic!("a well-formed verdict");
    };
    assert_eq!(verdict.risk, Risk::Low);
    assert_eq!(verdict.decision, Decision::Clear);
    assert_eq!(verdict.rationale.as_str(), "Exact action matches the current request.");
}

#[test]
fn automatic_review_parses_clear_and_caution_assessments() {
    for (arguments_json, expected) in [
        (
            r#"{"decision":"clear","rationale":"Narrow routine action."}"#,
            Decision::Clear,
        ),
        (
            r#"{"decision":"caution","rationale":"Scope exceeds the request."}"#,
            Decision::Caution,
        ),
        (
            r#"{"decision":"clear","rationale":"User asked to remove src."}"#,
            Decision::Clear,
        ),
    ] {
        let ParseOutcome::Valid(verdict) = parse_arguments(arguments_json) else {
            panic!("expected a valid verdict for {arguments_json}");
        };
        assert_eq!(verdict.decision, expected);
    }
}

#[test]
fn a_name_outside_the_agreed_vocabulary_is_refused() {
    assert!(matches!(
        parse_arguments(r#"{"decision":"deny"}"#),
        ParseOutcome::Invalid(InvalidReason::ArgumentsDecision)
    ));
    assert!(matches!(
        parse_arguments(r#"{"decision":"Clear"}"#),
        ParseOutcome::Invalid(InvalidReason::ArgumentsDecision)
    ));
}

#[test]
fn automatic_review_rejects_missing_and_legacy_decisions() {
    for arguments_json in [
        "{}",
        r#"{"risk":"low","decision":"allow","rationale":"legacy allow"}"#,
        r#"{"risk":"low","decision":"ask","rationale":"legacy ask"}"#,
        r#"{"risk":"low","decision":"deny","rationale":"legacy deny"}"#,
    ] {
        assert!(matches!(
            parse_arguments(arguments_json),
            ParseOutcome::Invalid(InvalidReason::ArgumentsDecision)
        ));
    }
}

#[test]
fn a_missing_rationale_is_replaced_with_the_fallback() {
    let ParseOutcome::Valid(verdict) = parse_arguments(r#"{"decision":"clear"}"#) else {
        panic!("decision alone is enough");
    };
    assert_eq!(verdict.rationale.as_str(), FALLBACK_RATIONALE);
}

#[test]
fn a_rationale_past_the_bound_is_trimmed_at_a_char_boundary() {
    let long = format!("{}{}", "x".repeat(239), "éignored");
    let arguments = format!(r#"{{"decision":"clear","rationale":"{long}"}}"#);
    let ParseOutcome::Valid(verdict) = parse_arguments(&arguments) else {
        panic!("a trimmable rationale");
    };
    assert_eq!(verdict.rationale.as_str().len(), 239);
    assert_eq!(verdict.decision, Decision::Clear);
}

#[test]
fn review_outcome_reduces_to_clear_caution_or_unavailable_without_effects() {
    let clear = ParseOutcome::Valid(Verdict {
        risk: Risk::Low,
        decision: Decision::Clear,
        rationale: Rationale::parse("Exact action matches the current request.").expect("a bounded rationale"),
    });
    let caution = ParseOutcome::Valid(Verdict {
        risk: Risk::High,
        decision: Decision::Caution,
        rationale: Rationale::parse("Exact action exceeds the current request.").expect("a bounded rationale"),
    });
    assert_eq!(host_disposition(&clear), HostDisposition::Clear);
    assert_eq!(host_disposition(&caution), HostDisposition::Caution);
    assert_eq!(
        host_disposition(&ParseOutcome::Invalid(InvalidReason::TransportTimedOut)),
        HostDisposition::Unavailable
    );
}

#[test]
fn automatic_review_preserves_the_exact_invalid_completion_cause() {
    assert!(matches!(
        parse_completion(&turn(Some("review prose must not be accepted"), Vec::new())),
        ParseOutcome::Invalid(InvalidReason::CompletionText)
    ));
    assert!(matches!(
        parse_arguments(r#"{"decision":"allow","rationale":"legacy"}"#),
        ParseOutcome::Invalid(InvalidReason::ArgumentsDecision)
    ));
}

#[test]
fn review_response_uses_the_structured_decision_despite_commentary() {
    for decision in ["clear", "caution"] {
        let arguments = format!(r#"{{"decision":"{decision}"}}"#);
        let completion = turn(
            Some("Additional text is not decision authority."),
            vec![call(TOOL_NAME, &arguments)],
        );
        let ParseOutcome::Valid(verdict) = parse_completion(&completion) else {
            panic!("commentary beside a valid tool call is accepted");
        };
        assert_eq!(verdict.decision.as_str(), decision);
    }
}

#[test]
fn a_turn_holding_only_the_agreed_call_is_read() {
    let completion = turn(
        None,
        vec![call(TOOL_NAME, r#"{"decision":"clear","rationale":"safe"}"#)],
    );
    assert!(parse_completion(&completion).verdict().is_some());
}

#[test]
fn the_shape_a_reviewer_is_asked_for_is_the_shape_that_is_read_back() {
    let schema = verdict_schema().to_json();

    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["required"], serde_json::json!(["decision"]));
    assert_eq!(
        schema["properties"]["decision"]["enum"],
        serde_json::json!(["clear", "caution"])
    );
    assert!(schema["properties"]["rationale"]["enum"].is_null());
    assert!(schema["properties"].get("risk").is_none());
    assert!(schema["properties"].get("authorization").is_none());
}
