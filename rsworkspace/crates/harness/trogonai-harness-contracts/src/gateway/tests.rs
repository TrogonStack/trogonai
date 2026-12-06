use trogonai_harness_types::provider::ProviderSelection;
use trogonai_harness_types::{ModelId, ToolCallId, ToolName};

use super::*;

fn gateway_replay(parts_json: &str) -> ProviderReplay {
    ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Gateway,
            model: ModelId::new("test").expect("a model"),
        },
        parts_json: parts_json.to_owned(),
    }
}

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("an id"),
        ToolName::new("search").expect("a name"),
        "{}".to_owned(),
    )
}

#[test]
fn split_provider_completion_retains_metadata_with_each_canonical_assistant_unit() {
    let replay = gateway_replay(
        "[{\"type\":\"reasoning\",\"text\":\"reason\"},{\"type\":\"tool-call\",\"toolCallId\":\"call\",\"providerOptions\":{\"vertex\":{\"thoughtSignature\":\"signed\"}}},{\"type\":\"text\",\"offset\":0,\"length\":4,\"providerOptions\":{\"openai\":{\"itemId\":\"text\"}}}]",
    );
    let calls = vec![call("call")];

    let reasoning_only = select_replay_parts(Some(&replay), &calls, false, true)
        .expect("reasoning")
        .expect("some replay");
    let text_only = select_replay_parts(Some(&replay), &[], true, false)
        .expect("text")
        .expect("some replay");

    let reasoning_parts: Value = serde_json::from_str(&reasoning_only.parts_json).expect("json");
    let text_parts: Value = serde_json::from_str(&text_only.parts_json).expect("json");

    assert_eq!(reasoning_parts.as_array().expect("array").len(), 2);
    assert_eq!(
        reasoning_parts[1]["providerOptions"]["vertex"]["thoughtSignature"],
        "signed"
    );
    assert_eq!(text_parts.as_array().expect("array").len(), 1);
    assert_eq!(text_parts[0]["providerOptions"]["openai"]["itemId"], "text");
}

#[test]
fn a_replay_from_another_route_is_refused() {
    let replay = ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Codex,
            model: ModelId::new("test").expect("a model"),
        },
        parts_json: "[]".to_owned(),
    };

    assert_eq!(
        select_replay_parts(Some(&replay), &[], true, true),
        Err(ProviderReplayError::InvalidProviderState)
    );
}

#[test]
fn nothing_selected_means_no_replay() {
    let replay = gateway_replay("[{\"type\":\"text\",\"offset\":0,\"length\":4}]");

    assert_eq!(select_replay_parts(Some(&replay), &[], false, false), Ok(None));
}

#[test]
fn an_unchanged_selection_borrows_the_original() {
    let replay = gateway_replay("[{\"type\":\"reasoning\",\"text\":\"why\"}]");

    let selected = select_replay_parts(Some(&replay), &[], false, true)
        .expect("selected")
        .expect("some");

    assert_eq!(selected, replay);
}

#[test]
fn max_effort_is_sent_as_the_highest_accepted_gateway_tier() {
    let effort = EffortName::new("max").expect("a name");
    assert_eq!(reasoning_wire_value(&effort), "xhigh");
}

#[test]
fn other_effort_names_pass_through_unchanged() {
    let effort = EffortName::new("high").expect("a name");
    assert_eq!(reasoning_wire_value(&effort), "high");
}
