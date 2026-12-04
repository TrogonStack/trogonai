use serde_json::json;

use super::*;

fn params(hooks: Value) -> Value {
    json!({"_meta": {"trogonai": {"promptHooks": hooks}}})
}

fn hook(points: &[&str]) -> Value {
    json!({
        "server": "peer",
        "tool": "peer_prompt_hook",
        "points": points,
        "arguments": {"session_id": "${session_id}", "prompt_id": "${prompt_id}", "hook_event_name": "UserPromptSubmit"},
    })
}

fn parsed(points: &[&str]) -> PromptHook {
    PromptHookConfig::from_params(Some(&params(json!({"hooks": [hook(points)]}))))
        .expect("valid")
        .expect("present")
        .hooks
        .remove(0)
}

#[test]
fn a_session_without_the_option_has_no_prompt_hooks() {
    assert_eq!(PromptHookConfig::from_params(Some(&json!({}))), Ok(None));
    assert_eq!(PromptHookConfig::from_params(None), Ok(None));
}

#[test]
fn a_hook_reads_its_server_tool_points_and_default_timeout() {
    let hook = parsed(&["turn_start", "tool_result", "stop", "wake"]);
    assert_eq!(hook.server, "peer");
    assert_eq!(hook.tool, "peer_prompt_hook");
    assert_eq!(
        hook.points,
        vec![
            HookPoint::TurnStart,
            HookPoint::ToolResult,
            HookPoint::Stop,
            HookPoint::Wake
        ]
    );
    assert_eq!(hook.timeout, DEFAULT_TIMEOUT);
    assert!(hook.context_pointer.is_none());
}

#[test]
fn wake_every_is_the_idle_wake_interval_and_absent_by_default() {
    let read = |value: Value| {
        PromptHookConfig::from_params(Some(&params(value)))
            .expect("valid")
            .expect("present")
            .wake_every
    };
    assert_eq!(read(json!({"hooks": [hook(&["wake"])]})), None);
    assert_eq!(
        read(json!({"hooks": [hook(&["wake"])], "wakeEveryMs": 250})),
        Some(MIN_WAKE_EVERY)
    );
    assert_eq!(
        read(json!({"hooks": [hook(&["wake"])], "wakeEveryMs": 3_600_000})),
        Some(MAX_WAKE_EVERY)
    );
}

#[test]
fn malformed_options_are_refused_with_the_member_they_name() {
    let missing = |path: &str| PromptHookConfigError::Missing { path: path.to_owned() };
    let timeout = PromptHookConfigError::Timeout {
        path: ".hooks[0]".to_owned(),
    };
    let cases = [
        (
            json!([]),
            PromptHookConfigError::WrongType {
                path: String::new(),
                expected: "an object",
            },
        ),
        (
            json!({"hook": []}),
            PromptHookConfigError::Unknown {
                path: ".hook".to_owned(),
            },
        ),
        (
            json!({"hooks": [{"server": "s", "tool": "t", "points": ["before"]}]}),
            PromptHookConfigError::UnknownPoint {
                path: ".hooks[0].points".to_owned(),
                name: "before".to_owned(),
            },
        ),
        (
            json!({"hooks": [{"server": "s", "points": ["stop"]}]}),
            missing(".hooks[0].tool"),
        ),
        (
            json!({"hooks": [{"server": "s", "tool": "t", "points": []}]}),
            missing(".hooks[0].points"),
        ),
        (
            json!({"hooks": [{"server": "s", "tool": "t", "points": ["stop"], "timeoutMs": 0}]}),
            timeout.clone(),
        ),
        (
            json!({"hooks": [{"server": "s", "tool": "t", "points": ["stop"], "timeoutMs": 30001}]}),
            timeout,
        ),
        (
            json!({"hooks": [hook(&["wake"])], "wakeEveryMs": 249}),
            PromptHookConfigError::WakeEvery,
        ),
        (
            json!({"hooks": [hook(&["wake"])], "wakeEveryMs": 3_600_001}),
            PromptHookConfigError::WakeEvery,
        ),
        (
            json!({"hooks": [hook(&["wake"])], "wakeEveryMs": "1000"}),
            PromptHookConfigError::WakeEvery,
        ),
        (
            json!({"hooks": [hook(&["turn_start", "stop"])], "wakeEveryMs": 1000}),
            PromptHookConfigError::WakeEveryWithoutWakeHook,
        ),
        (
            json!({"hooks": [{"server": "s", "tool": "t", "points": ["stop"], "contextPointer": "a"}]}),
            PromptHookConfigError::Pointer {
                path: ".hooks[0].contextPointer".to_owned(),
            },
        ),
        (
            json!({"hooks": [{"server": "s", "tool": "t", "points": ["stop"], "arguments": {"x": "${user}"}}]}),
            PromptHookConfigError::UnknownVariable {
                path: ".hooks[0].arguments.x".to_owned(),
                name: "user".to_owned(),
            },
        ),
    ];
    for (value, expected) in cases {
        let error = PromptHookConfig::from_params(Some(&params(value.clone()))).expect_err("refused");
        assert_eq!(error, expected, "{value}");
    }
    let many: Vec<Value> = (0..=MAX_HOOKS).map(|_| hook(&["stop"])).collect();
    assert_eq!(
        PromptHookConfig::from_params(Some(&params(json!({"hooks": many})))),
        Err(PromptHookConfigError::TooMany)
    );
}

#[test]
fn templates_substitute_every_variable_and_leave_literals_alone() {
    let arguments = json!({
        "session_id": "${session_id}",
        "prompt_id": "${prompt_id}",
        "label": "turn ${turn_id} at ${hook_point}",
        "fixed": "UserPromptSubmit",
        "nested": [{"n": 3, "s": "${session_id}"}],
    });
    let rendered = render_arguments(
        arguments.as_object().expect("object"),
        &HookVariables {
            session_id: "s-1",
            turn_id: Some(4),
            prompt_id: "t4-tool_result-9",
            point: HookPoint::ToolResult,
        },
    );
    assert_eq!(
        rendered,
        json!({
            "session_id": "s-1",
            "prompt_id": "t4-tool_result-9",
            "label": "turn 4 at tool_result",
            "fixed": "UserPromptSubmit",
            "nested": [{"n": 3, "s": "s-1"}],
        })
    );
}

#[test]
fn a_claude_code_hook_output_maps_to_its_additional_context() {
    let hook = parsed(&["stop"]);
    let text = r#"{"hookSpecificOutput":{"additionalContext":"Peer says hi\n{\"batch_id\":\"batch-1\"}","hookEventName":"UserPromptSubmit"}}"#;
    let mapped = map_result(&hook, &HookToolResult::text(text)).expect("context");
    assert_eq!(mapped.text, "Peer says hi\n{\"batch_id\":\"batch-1\"}");
    let empty = r#"{"hookSpecificOutput":{"additionalContext":"","hookEventName":"UserPromptSubmit"}}"#;
    assert_eq!(map_result(&hook, &HookToolResult::text(empty)), None);
}

#[test]
fn plain_text_maps_to_itself_and_blank_text_to_nothing() {
    let hook = parsed(&["stop"]);
    assert_eq!(
        map_result(&hook, &HookToolResult::text("  two new messages \n")).map(|m| m.text),
        Some("two new messages".to_owned())
    );
    assert_eq!(map_result(&hook, &HookToolResult::text(" \n")), None);
}

#[test]
fn the_envelope_yields_its_text_items_and_structured_content() {
    let envelope = json!({
        "server": "peer",
        "tool": "peer_prompt_hook",
        "result": {
            "content": [
                {"type": "text", "text": "one"},
                {"type": "image", "data": "..."},
                {"type": "text", "text": "two"}
            ],
            "structuredContent": {"inbox": 2},
            "isError": false
        }
    });
    assert_eq!(
        HookToolResult::from_envelope(&envelope.to_string()),
        Some(HookToolResult {
            text: "one\ntwo".to_owned(),
            structured: Some(json!({"inbox": 2})),
        })
    );
    assert_eq!(HookToolResult::from_envelope("not json"), None);
}

#[test]
fn structured_content_is_the_document_pointers_read() {
    let mut hook = parsed(&["stop"]);
    hook.context_pointer = Some("/summary".to_owned());
    let result = HookToolResult {
        text: "ignored".to_owned(),
        structured: Some(json!({"summary": "from structure"})),
    };
    assert_eq!(
        map_result(&hook, &result).map(|m| m.text),
        Some("from structure".to_owned())
    );
}

#[test]
fn a_context_pointer_picks_the_value_and_requires_json() {
    let mut hook = parsed(&["stop"]);
    hook.context_pointer = Some("/inbox/summary".to_owned());
    assert_eq!(
        map_result(&hook, &HookToolResult::text(r#"{"inbox":{"summary":"one"}}"#)).map(|m| m.text),
        Some("one".to_owned())
    );
    assert_eq!(
        map_result(&hook, &HookToolResult::text(r#"{"inbox":{"summary":{"n":1}}}"#)).map(|m| m.text),
        Some(r#"{"n":1}"#.to_owned())
    );
    assert_eq!(map_result(&hook, &HookToolResult::text(r#"{"inbox":{}}"#)), None);
    assert_eq!(map_result(&hook, &HookToolResult::text("not json")), None);
}

#[test]
fn the_same_context_is_delivered_once_per_hook() {
    let hooks = PromptHooks::new(PromptHookConfig {
        hooks: vec![parsed(&["tool_result"]), parsed(&["stop"])],
        ..PromptHookConfig::default()
    });
    let first = map_result(&hooks.config().hooks[0], &HookToolResult::text("batch-1")).expect("context");
    assert!(hooks.first_delivery(0, &first));
    assert!(!hooks.first_delivery(0, &first));
    assert!(hooks.first_delivery(1, &first), "each hook remembers its own");
    let second = map_result(&hooks.config().hooks[0], &HookToolResult::text("batch-2")).expect("context");
    assert!(hooks.first_delivery(0, &second));
}

#[test]
fn a_dedupe_pointer_names_the_identity_instead_of_the_text() {
    let mut hook = parsed(&["stop"]);
    hook.context_pointer = Some("/text".to_owned());
    hook.dedupe_pointer = Some("/id".to_owned());
    let a = map_result(&hook, &HookToolResult::text(r#"{"id":"b1","text":"one"}"#)).expect("context");
    let b = map_result(&hook, &HookToolResult::text(r#"{"id":"b1","text":"one, reworded"}"#)).expect("context");
    let c = map_result(&hook, &HookToolResult::text(r#"{"id":"b2","text":"one"}"#)).expect("context");
    assert_eq!(a.key, b.key);
    assert_ne!(a.key, c.key);
}

#[test]
fn long_context_is_cut_at_a_character_boundary() {
    let hook = parsed(&["stop"]);
    let text = "é".repeat(MAX_CONTEXT_BYTES);
    let mapped = map_result(&hook, &HookToolResult::text(text)).expect("context");
    assert!(mapped.text.len() <= MAX_CONTEXT_BYTES);
    assert!(mapped.text.chars().all(|c| c == 'é'));
}

#[test]
fn a_stop_continuation_is_spent_per_turn() {
    let hooks = PromptHooks::new(PromptHookConfig::default());
    assert!(!hooks.stop_continued(3));
    hooks.mark_stop_continued(3);
    assert!(hooks.stop_continued(3));
    assert!(!hooks.stop_continued(4));
}

#[test]
fn wake_context_is_held_until_a_turn_takes_it() {
    let hooks = PromptHooks::new(PromptHookConfig::default());
    assert!(!hooks.has_held());
    hooks.hold("one".to_owned());
    hooks.hold("two".to_owned());
    assert!(hooks.has_held());
    assert_eq!(hooks.take_held(), vec!["one".to_owned(), "two".to_owned()]);
    assert!(hooks.take_held().is_empty());
}

#[test]
fn every_hook_tool_is_hidden_and_no_other() {
    let config = PromptHookConfig::from_params(Some(&params(json!({
        "hooks": [hook(&["stop"])],
    }))))
    .expect("valid")
    .expect("present");
    assert!(config.hides("peer", "peer_prompt_hook"));
    assert!(!config.hides("peer", "peer_send"));
    assert!(!config.hides("other", "peer_prompt_hook"));
}
