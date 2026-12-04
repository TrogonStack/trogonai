use trogonai_harness_types::{ModelId, ToolCallId, ToolName};

use super::*;

fn route(provider: ProviderId) -> ProviderSelection {
    ProviderSelection {
        provider,
        model: ModelId::new("rust-fixture-model").expect("a model"),
    }
}

fn gateway_replay(parts_json: &str) -> ProviderReplay {
    ProviderReplay {
        source: route(ProviderId::Gateway),
        parts_json: parts_json.to_owned(),
    }
}

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("an id"),
        ToolName::new("read_file").expect("a name"),
        "{}".to_owned(),
    )
}

#[test]
fn empty_assistant_history_keeps_matching_replay_unchanged() {
    let replay = gateway_replay("[{\"type\":\"reasoning\",\"text\":\"why\"}]");
    let mut messages = vec![Message::Assistant {
        content: Some(String::new()),
        tool_calls: vec![call("read")],
        provider_replay: Some(replay.clone()),
        standalone_response: false,
    }];

    project_empty_history_replay(&mut messages, &route(ProviderId::Gateway)).expect("projection succeeds");

    assert_eq!(messages[0].provider_replay(), Some(&replay));
}

#[test]
fn empty_assistant_history_projects_reasoning_only_replay() {
    let replay = gateway_replay(
        "[{\"type\":\"reasoning\",\"text\":\"retained\"},{\"type\":\"tool-call\",\"toolCallId\":\"read\"},{\"type\":\"text\",\"offset\":0,\"length\":6}]",
    );
    let mut messages = vec![Message::Assistant {
        content: Some(String::new()),
        tool_calls: vec![call("read")],
        provider_replay: Some(replay.clone()),
        standalone_response: false,
    }];

    project_empty_history_replay(&mut messages, &route(ProviderId::Gateway)).expect("projection succeeds");

    let projected = messages[0].provider_replay().expect("some replay");
    assert_ne!(projected.parts_json, replay.parts_json);
    assert!(projected.parts_json.contains("retained"));
    assert!(!projected.parts_json.contains("\"offset\""));
}

#[test]
fn discarded_completion_prose_fails_without_mutating_the_completion() {
    let selection = route(ProviderId::Gateway);
    let mut completion = ProviderCompletion {
        content: Some("prose".to_owned()),
        provider_state_json: Some("{}".to_owned()),
        ..ProviderCompletion::default()
    };
    let prior = completion.clone();
    assert_eq!(
        discard_completion_prose(&mut completion, &selection),
        Err(ProviderReplayError::InvalidProviderState)
    );
    assert_eq!(completion, prior);
}

#[test]
fn discarded_completion_prose_drops_prose_and_keeps_projected_replay() {
    let selection = route(ProviderId::Gateway);
    let replay = gateway_replay("[{\"type\":\"reasoning\",\"text\":\"why\"}]");
    let mut completion = ProviderCompletion {
        content: Some("prose".to_owned()),
        provider_state_json: Some(replay.parts_json.clone()),
        ..ProviderCompletion::default()
    };
    discard_completion_prose(&mut completion, &selection).expect("discard succeeds");
    assert!(completion.content.is_none());
    assert_eq!(
        completion.provider_state_json.as_deref(),
        Some(replay.parts_json.as_str())
    );
}

#[test]
fn discarded_completion_prose_without_replay_only_clears_prose() {
    let selection = route(ProviderId::Gateway);
    let mut completion = ProviderCompletion {
        content: Some("prose".to_owned()),
        ..ProviderCompletion::default()
    };
    discard_completion_prose(&mut completion, &selection).expect("discard succeeds");
    assert!(completion.content.is_none());
    assert!(completion.provider_state_json.is_none());
}
