use super::*;
use crate::id::ModelId;
use crate::provider::ProviderId;

fn call(args: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("id"),
        ToolName::new("read").expect("name"),
        args.to_string(),
    )
}

#[test]
fn a_diagnostic_reports_positions_for_each_failure() {
    let cut = "{\"request\":{\"task\":\"TROGONAI_REJECTED_SOURCE_SENTINEL and more";
    let truncated = ArgumentDiagnostic::of(cut).expect("malformed");
    assert_eq!(truncated.failure(), ArgumentFailure::Truncated);
    assert_eq!(truncated.received_bytes(), cut.len());
    assert_eq!(truncated.error_offset(), Some(cut.len()));
    assert_eq!(truncated.failure().as_str(), "truncated");

    let trailing = "{\"path\":\"a\",}";
    let syntax = ArgumentDiagnostic::of(trailing).expect("malformed");
    assert_eq!(syntax.failure().as_str(), "syntax_error");
    assert_eq!(syntax.error_offset(), Some(trailing.len() - 1));

    let repeated = ArgumentDiagnostic::of("{\"a\":1,\"a\":2}").expect("malformed");
    assert_eq!(repeated.failure(), ArgumentFailure::RejectedValue);
    assert_eq!(repeated.error_offset(), None);

    assert_eq!(ArgumentDiagnostic::of("{\"a\":1}"), None);
    assert_eq!(
        ArgumentDiagnostic::of("[1]"),
        None,
        "a complete non-object document is not malformed"
    );
}

#[test]
fn classifies_malformed_arguments() {
    assert_eq!(
        call("{\"path\":").argument_integrity(),
        ArgumentIntegrity::MalformedJson
    );
    assert_eq!(call("{\"path\":\"a\"}").argument_integrity(), ArgumentIntegrity::Valid);
}

#[test]
fn a_call_trogonai_runs_itself_needs_named_arguments() {
    for args in ["[1,2]", "\"text\"", "42", "null", "true"] {
        assert_eq!(
            call(args).argument_integrity(),
            ArgumentIntegrity::NonObjectJson,
            "{args}"
        );
    }
    assert_eq!(
        call("  \n {\"path\":\"a\"} ").argument_integrity(),
        ArgumentIntegrity::Valid,
        "leading whitespace does not hide the object"
    );
}

#[test]
fn a_call_the_provider_already_ran_is_only_held_to_being_a_document() {
    let executed = ToolCall::provider_executed(
        ToolCallId::new("c1").expect("id"),
        ToolName::new("web_search").expect("name"),
        "[1,2]".to_owned(),
        "ok".to_owned(),
    );
    assert_eq!(executed.argument_integrity(), ArgumentIntegrity::Valid);
}

fn route(provider: ProviderId, model: &str) -> ProviderSelection {
    ProviderSelection {
        provider,
        model: ModelId::new(model).expect("model"),
    }
}

fn replayed(source: &ProviderSelection) -> Message {
    Message::Assistant {
        content: Some("answer".to_owned()),
        tool_calls: Vec::new(),
        provider_replay: Some(ProviderReplay {
            source: source.clone(),
            parts_json: "[]".to_owned(),
        }),
        standalone_response: false,
    }
}

#[test]
fn a_replay_is_kept_only_for_the_route_that_wrote_it() {
    let source = route(ProviderId::Gateway, "model");
    let messages = vec![replayed(&source)];
    assert!(
        project_provider_replay(&messages, &source).is_none(),
        "a history the route already wrote needs no projection"
    );

    for other in [
        route(ProviderId::Codex, "model"),
        route(ProviderId::Grok, "model"),
        route(ProviderId::Gateway, "different"),
    ] {
        let projected = project_provider_replay(&messages, &other).expect("a projection");
        assert_eq!(projected[0].provider_replay(), None);
        assert_eq!(
            projected[0].content(),
            Some("answer"),
            "dropping the replay leaves the prose the model wrote"
        );
        assert!(
            messages[0].provider_replay().is_some(),
            "the history the projection was read from is left alone"
        );
        assert!(
            project_provider_replay(&projected, &other).is_none(),
            "projecting twice finds nothing left to drop"
        );
    }
}

#[test]
fn a_model_turn_without_tool_work_stands_on_its_own_only_when_it_says_so() {
    let source = route(ProviderId::Gateway, "model");
    assert!(!Message::assistant(Some("done".into()), Vec::new()).stands_on_its_own());
    assert!(replayed(&source).stands_on_its_own());
    assert!(
        Message::Assistant {
            content: Some("done".to_owned()),
            tool_calls: Vec::new(),
            provider_replay: None,
            standalone_response: true,
        }
        .stands_on_its_own()
    );
    assert!(
        !Message::user("hi").stands_on_its_own(),
        "only a model turn is ever cut for having opened no tool work"
    );
}

#[test]
fn tool_calls_are_empty_off_the_assistant_role() {
    assert!(Message::user("hi").tool_calls().is_empty());
}

#[test]
fn round_trips_through_json() {
    let msg = Message::tool_result(
        ToolCallId::new("c1").expect("id"),
        ToolName::new("read").expect("name"),
        "ok",
        ToolStatus::Success,
    );
    let encoded = serde_json::to_string(&msg).expect("encode");
    assert_eq!(serde_json::from_str::<Message>(&encoded).expect("decode"), msg);
}

#[test]
fn permission_feedback_reaches_the_provider_as_a_user_message() {
    let feedback = Message::permission_feedback("run it, but read the file first");
    assert_eq!(feedback.role(), Role::User);
    assert!(feedback.is_permission_feedback());
    assert!(
        !Message::user("run it, but read the file first").is_permission_feedback(),
        "a prompt that reads like feedback is still a prompt"
    );
}

#[test]
fn feedback_that_names_no_call_answers_for_the_last_result() {
    let unnamed = Message::permission_feedback("go ahead");
    assert_eq!(unnamed.tool_call_id(), None);

    let named = unnamed.about_call(ToolCallId::new("c7").expect("id"));
    assert_eq!(
        named.tool_call_id().map(ToolCallId::as_str),
        Some("c7"),
        "naming a call is what separates feedback from the result it follows"
    );
}

#[test]
fn a_prompt_cannot_name_a_call_and_a_result_always_names_one() {
    assert_eq!(Message::user("hello").tool_call_id(), None);
    assert_eq!(Message::system("rules").tool_call_id(), None);
    assert_eq!(
        Message::tool_result(
            ToolCallId::new("c1").expect("id"),
            ToolName::new("read").expect("name"),
            "ok",
            ToolStatus::Success,
        )
        .tool_call_id()
        .map(ToolCallId::as_str),
        Some("c1")
    );
}

#[test]
fn provider_prompt_projection_records_where_the_current_user_message_sits() {
    let projection = ProviderPromptProjection {
        instructions: vec![Message::system("stable")],
        messages: vec![Message::user("history"), Message::user("pending")],
        current_user_index: 1,
    };
    assert_eq!(projection.messages.len(), 2);
    assert_eq!(projection.current_user_index, 1);
}

#[test]
fn a_clamped_result_looks_whole_until_its_memory_is_read() {
    let plain = Message::tool_result(
        ToolCallId::new("c1").expect("id"),
        ToolName::new("read").expect("name"),
        "first 64 KB",
        ToolStatus::Success,
    );
    assert_eq!(plain.memory(), None);

    let remembered = plain.remembering(ToolResultMemory::inline(200_000, 65_536, true));
    assert!(
        remembered.memory().expect("a memory").was_truncated(),
        "the text alone cannot say the rest was withheld"
    );
}

#[test]
fn only_a_model_turn_can_say_nothing() {
    assert_eq!(Message::user("hi").content(), Some("hi"));
    assert_eq!(Message::assistant(None, Vec::new()).content(), None);
    assert_eq!(
        Message::assistant(Some("done".into()), Vec::new()).content(),
        Some("done")
    );
}

#[test]
fn every_role_the_provider_knows_has_a_message_that_answers_it() {
    assert_eq!(Message::system("rules").role(), Role::System);
    assert_eq!(Message::user("hi").role(), Role::User);
    assert_eq!(Message::assistant(None, vec![call("{}")]).role(), Role::Assistant);
    assert_eq!(
        Message::tool_result(
            ToolCallId::new("c1").expect("id"),
            ToolName::new("read").expect("name"),
            "ok",
            ToolStatus::Success,
        )
        .role(),
        Role::Tool
    );
}

#[test]
fn a_renamed_call_goes_back_under_the_id_its_route_issued() {
    let source = route(ProviderId::Gateway, "model");
    let id = |value: &str| ToolCallId::new(value).expect("id");
    let name = ToolName::new("read_file").expect("name");
    let step = |call: ToolCall| {
        let answered = call.id.clone();
        [
            Message::assistant(None, vec![call]),
            Message::tool_result(answered, name.clone(), "ok", ToolStatus::Success),
        ]
    };
    let first = ToolCall::local(id("call_0"), name.clone(), "{}".to_owned());
    let mut second = ToolCall::local(id("call_0-r2"), name.clone(), "{}".to_owned());
    second.issued_as = Some(IssuedCallId {
        id: id("call_0"),
        source: source.clone(),
    });
    let messages = [step(first), step(second)].concat();

    let sent = project_provider_replay(&messages, &source).expect("a projection");
    for pair in sent.chunks(2) {
        assert_eq!(pair[0].tool_calls()[0].id, id("call_0"));
        assert!(matches!(&pair[1], Message::ToolResult { tool_call_id, .. } if *tool_call_id == id("call_0")));
    }
    assert!(
        project_provider_replay(&sent, &source).is_none(),
        "projecting twice finds nothing left to restore"
    );
    assert!(
        project_provider_replay(&messages, &route(ProviderId::Codex, "model")).is_none(),
        "another route is sent the ids that are unique in the turn"
    );
}
