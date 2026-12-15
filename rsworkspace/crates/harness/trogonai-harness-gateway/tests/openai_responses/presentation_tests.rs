use super::*;
use trogonai_harness_contracts::provider::{
    ResponsesCacheFormat, ResponsesCacheKey, ResponsesInstructions, ResponsesMessages, ResponsesOutputLimit,
    ResponsesPresentation,
};
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};
use trogonai_harness_types::context_projection::project_with_statuses;

fn prepared() -> ProviderRequest {
    let mut turn = with_effort(request(opening()), "high");
    turn.options.max_output_tokens = Some(128_000);
    turn.options.provider.responses = ResponsesPresentation {
        instructions: ResponsesInstructions::TopLevel,
        messages: ResponsesMessages::Explicit,
        omit_tool_strict: true,
        implicit_auto_choice: true,
        omit_reasoning_summary: true,
        output_limit: ResponsesOutputLimit::OmitModelDefault,
        session_cache: Some(ResponsesCacheFormat::Compact),
        parallel_tool_calls: Some(true),
        include_empty_tools: true,
        replay_item_ids: false,
        developer_status: true,
    };
    turn.options.provider.prompt_cache_key = ResponsesCacheKey::new(&"a".repeat(32));
    turn
}

fn sent(spec: &ConfiguredProviderSpec, turn: ProviderRequest) -> Value {
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(spec, &script, turn).outcome.expect("settles");
    script.bodies().remove(0)
}

#[test]
fn only_an_unchanged_runtime_status_can_use_the_developer_role() {
    let note = ContextNote {
        kind: ContextNoteKind::StepStatus,
        sources: Vec::new(),
        text: "[harness] turn 1 | context 8 tokens".to_owned(),
    };
    let mut raw = opening();
    raw.push(Message::user(note.render()));
    raw.push(Message::ContextNote { note: note.clone() });
    let mut turn = prepared();
    (turn.messages, _, turn.options.provider.statuses) = project_with_statuses(&raw, 2);
    let wire = sent(&spec(), turn.clone());
    assert_eq!(wire["input"][1]["role"], "user");
    assert_eq!(
        wire["input"][2],
        json!({
            "type":"message", "role":"developer", "content":[{"type":"input_text", "text":note.text}]
        })
    );

    turn.options.provider.responses.developer_status = false;
    assert_eq!(sent(&spec(), turn.clone())["input"][2]["role"], "user");
    turn.options.provider.responses.developer_status = true;
    *turn.messages.last_mut().expect("status carrier") = Message::user(format!("{} edited", note.render()));
    assert_eq!(sent(&spec(), turn.clone())["input"][2]["role"], "user");
    turn.options.provider.statuses = Default::default();
    *turn.messages.last_mut().expect("status carrier") = Message::user(note.render());
    assert_eq!(sent(&spec(), turn)["input"][2]["role"], "user");
}

#[test]
fn explicit_messages_and_top_level_instructions_omit_defaults() {
    assert_eq!(
        sent(&spec(), prepared()),
        json!({
            "model": MODEL, "store": false, "stream": true,
            "instructions": "You are a careful engineer.\n\nThe project uses TOML.",
            "input": [{"type": "message", "role": "user",
                       "content": [{"type": "input_text", "text": "Read the config."}]}],
            "tools": [{"type": "function", "name": "read_file", "description": "Read a file",
                       "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}}],
            "reasoning": {"effort": "high"}, "include": ["reasoning.encrypted_content"],
            "prompt_cache_key": "a".repeat(32), "parallel_tool_calls": true
        })
    );
}

#[test]
fn implicit_tool_defaults_compose_with_developer_instructions_and_reasoning_summary() {
    let mut turn = with_effort(request(opening()), "medium");
    turn.options.provider.responses = ResponsesPresentation {
        implicit_auto_choice: true,
        omit_tool_strict: true,
        session_cache: Some(ResponsesCacheFormat::Hyphenated),
        replay_item_ids: true,
        ..Default::default()
    };
    let key = [
        "b".repeat(8),
        "b".repeat(4),
        "b".repeat(4),
        "b".repeat(4),
        "b".repeat(12),
    ]
    .join("-");
    turn.options.provider.prompt_cache_key = ResponsesCacheKey::new(&key);
    turn.options.max_output_tokens = Some(64_000);
    assert_eq!(
        sent(&spec(), turn),
        json!({
            "model": MODEL, "store": false, "stream": true,
            "input": [{"role":"developer", "content":"You are a careful engineer.\n\nThe project uses TOML."},
                      {"role": "user", "content": [{"type": "input_text", "text": "Read the config."}]}],
            "tools": [{"type": "function", "name": "read_file", "description": "Read a file",
                       "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}}],
            "reasoning": {"effort": "medium", "summary": "auto"}, "include": ["reasoning.encrypted_content"],
            "prompt_cache_key": key, "max_output_tokens": 64_000
        })
    );
}

#[test]
fn only_an_implicit_choice_and_known_model_default_can_be_omitted() {
    for (choice, expected) in [
        (ToolChoice::None, json!("none")),
        (ToolChoice::Required, json!("required")),
        (
            ToolChoice::Named(ToolName::new("read_file").expect("tool")),
            json!({"type":"function","name":"read_file"}),
        ),
    ] {
        let mut turn = prepared();
        turn.tool_choice = choice;
        turn.options.provider.parallel_tool_calls = Some(false);
        turn.options.max_output_tokens = Some(4096);
        let body = sent(&spec(), turn);
        assert_eq!(body["tool_choice"], expected);
        assert_eq!(body["parallel_tool_calls"], false);
        assert_eq!(body["max_output_tokens"], 4096);
    }
    let mut explicit = prepared();
    explicit.options.provider.responses.output_limit = ResponsesOutputLimit::Explicit;
    assert_eq!(sent(&spec(), explicit)["max_output_tokens"], 128_000);

    let mut unknown = spec();
    unknown.model_metadata[0].max_output_tokens = None;
    assert_eq!(sent(&unknown, prepared())["max_output_tokens"], 128_000);
}

#[test]
fn an_empty_list_and_summary_budget_can_be_requested_together() {
    let mut turn = prepared();
    turn.tools.clear();
    turn.options.max_output_tokens = Some(16_384);
    let body = sent(&spec(), turn);
    assert_eq!(body["tools"], json!([]));
    assert_eq!(body["parallel_tool_calls"], true);
    assert_eq!(body["max_output_tokens"], 16_384);
    assert!(body.get("tool_choice").is_none());
}

#[test]
fn cache_keys_are_bounded_opaque_and_explicitly_enabled() {
    for invalid in [
        "a".repeat(31),
        "a".repeat(33),
        "x".repeat(32),
        "-".repeat(36),
        " ".repeat(32),
    ] {
        assert!(ResponsesCacheKey::new(&invalid).is_none());
    }
    let mut turn = prepared();
    assert!(!format!("{:?}", turn.options.provider).contains(&"a".repeat(32)));
    turn.options.provider.responses.session_cache = Some(ResponsesCacheFormat::Hyphenated);
    assert!(sent(&spec(), turn.clone()).get("prompt_cache_key").is_none());
    turn.options.provider.responses.session_cache = None;
    assert!(sent(&spec(), turn).get("prompt_cache_key").is_none());
}

#[test]
fn explicit_messages_keep_user_authority_and_leave_image_detail_and_assistant_status_implicit() {
    let mut turn = prepared();
    turn.images = VerifiedImages::attached_to(2, vec![VerifiedSnapshot::from_admitted(b"png".to_vec(), "image/png")]);
    turn.messages.push(Message::Assistant {
        content: Some("Done.".to_owned()),
        tool_calls: Vec::new(),
        provider_replay: None,
        standalone_response: false,
    });
    turn.messages.push(Message::user("[step 2]"));
    let mut model = spec();
    model.model_metadata[0].supports_vision = Some(true);
    let body = sent(&model, turn);
    assert_eq!(
        body["input"][0]["content"][1],
        json!({"type":"input_image", "image_url":"data:image/png;base64,cG5n"})
    );
    assert_eq!(
        body["input"][1],
        json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done.","annotations":[]}]})
    );
    assert_eq!(body["input"][2]["role"], "user");
}

#[test]
fn same_route_replay_preserves_function_item_identity_separately_from_the_call_id() {
    let mut first = request(opening());
    first.options.provider.responses.replay_item_ids = true;
    let script = Script::default().answering(200, tool_turn_wire());
    let completion = run(&spec(), &script, first).outcome.expect("tool turn");
    let saved = saved_replay(&spec(), completion.provider_state_json.as_deref().expect("replay"));
    let mut next = request(after_tool_turn(Some(saved), &completion));
    next.options.provider.responses.replay_item_ids = true;
    let body = sent(&spec(), next.clone());
    assert_eq!(
        body["input"][3],
        json!({"type":"function_call","id":"fc_1","call_id":"call_1","status":"completed",
        "name":"read_file","arguments":r#"{"path":"app.toml"}"#})
    );
    assert_eq!(body["input"][4]["call_id"], "call_1");
    next.options.provider.responses.replay_item_ids = false;
    let ordinary = sent(&spec(), next);
    assert!(ordinary["input"][3].get("id").is_none());
    assert!(ordinary["input"][3].get("status").is_none());
}

#[test]
fn same_route_replay_keeps_a_single_message_item_id_only_when_requested() {
    let mut first = request(opening());
    first.options.provider.responses.replay_item_ids = true;
    let script = Script::default().answering(200, text_turn_wire("Ready."));
    let completion = run(&spec(), &script, first.clone()).outcome.expect("text turn");
    let saved = saved_replay(&spec(), completion.provider_state_json.as_deref().expect("replay"));
    first.messages.push(Message::Assistant {
        content: completion.content,
        tool_calls: Vec::new(),
        provider_replay: Some(saved),
        standalone_response: false,
    });
    first.messages.push(Message::user("Next."));
    let body = sent(&spec(), first.clone());
    assert_eq!(body["input"][2]["id"], "msg_1");
    assert_eq!(body["input"][2]["status"], "completed");
    first.options.provider.responses.replay_item_ids = false;
    assert!(sent(&spec(), first)["input"][2].get("id").is_none());
}

#[test]
fn replay_references_never_supply_another_call_or_change_its_arguments() {
    let completion = settled_tool_turn();
    let saved = saved_replay(
        &spec(),
        &json!([
            {"type":"function_call_id", "id":"fc_other", "call_id":"other"},
            {"type":"function_call_id", "id":"fc_actual", "call_id":"call_1", "name":"other", "arguments":"{}"}
        ])
        .to_string(),
    );
    let mut turn = request(after_tool_turn(Some(saved), &completion));
    turn.options.provider.responses.replay_item_ids = true;
    let body = sent(&spec(), turn);
    assert_eq!(
        input_types(&body),
        ["role:developer", "role:user", "function_call", "function_call_output"]
    );
    assert_eq!(body["input"][2]["id"], "fc_actual");
    assert_eq!(body["input"][2]["name"], "read_file");
    assert_eq!(body["input"][2]["arguments"], r#"{"path":"app.toml"}"#);
}

#[test]
fn replay_rejects_duplicate_or_oversize_item_references_before_sending() {
    let completion = settled_tool_turn();
    let entry = json!({"type":"function_call_id", "id":"fc_1", "call_id":"call_1"});
    for references in [
        json!([entry, entry]),
        json!([{"type":"function_call_id","id":"f".repeat(1025),"call_id":"call_1"}]),
    ] {
        let saved = saved_replay(&spec(), &references.to_string());
        let mut turn = request(after_tool_turn(Some(saved), &completion));
        turn.options.provider.responses.replay_item_ids = true;
        let script = Script::default();
        assert!(run(&spec(), &script, turn).outcome.is_err());
        assert!(script.sent().is_empty());
    }
}
