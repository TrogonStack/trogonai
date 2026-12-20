use super::*;
use trogonai_harness_types::{HistoryTurn, ToolCallId, ToolName, TurnId, UserTurn};

#[test]
fn work_item_round_trips_through_cooperative_work() {
    let item = WorkItem::CompactContext {
        turn_id: TurnId::new(7),
        operation_id: None,
    };
    match item.as_cooperative_work() {
        CooperativeWork::CompactContext { turn_id, operation_id } => {
            assert_eq!(turn_id, TurnId::new(7));
            assert_eq!(operation_id, None);
        }
        CooperativeWork::Prompt(_) => panic!("expected compaction work"),
    }
}

#[test]
fn resolve_tool_action_display_target_prefers_explicit_path() {
    let call = ToolCall {
        id: ToolCallId::new("call").expect("call id"),
        name: ToolName::new("read").expect("tool name"),
        arguments_json: r#"{"path":"src/main.rs"}"#.to_owned(),
        provenance: trogonai_harness_types::Provenance::Local,
        provisional_id: None,
        issued_as: None,
        resolved_display_target: None,
    };
    assert_eq!(
        resolve_tool_action_display_target(&call, Some("explicit.rs")).as_deref(),
        Some("explicit.rs")
    );
    assert_eq!(
        resolve_tool_action_display_target(&call, None).as_deref(),
        Some("src/main.rs")
    );
}

#[test]
fn fast_mode_model_bound_requires_binding_when_fast_mode_is_on() {
    assert!(fast_mode_model_bound(false, false));
    assert!(fast_mode_model_bound(true, true));
    assert!(!fast_mode_model_bound(true, false));
}

#[test]
fn finish_prompt_presentation_commits_and_notifies() {
    let mut committed = false;
    let mut notified = false;
    let finished = FinishedPrompt::new(HistoryTurn::Interrupted(Box::new(
        trogonai_harness_types::InterruptedHistoryTurn::cancelled(UserTurn::new("done")),
    )));
    let result = finish_prompt_presentation(
        |_| {
            committed = true;
            Ok(())
        },
        || notified = true,
        finished,
    )
    .expect("finish succeeds");
    assert_eq!(result, FinishResult::Committed);
    assert!(committed);
    assert!(notified);
}

#[test]
fn provider_catalog_selects_one_route_label() {
    let routes = trogonai_harness_types::ByProvider::new(Some("Gateway"), Some("Codex"), Some("Grok"));
    assert_eq!(provider_catalog(&routes, ProviderId::Gateway), Some("Gateway"));
    assert_eq!(provider_catalog(&routes, ProviderId::Codex), Some("Codex"));
}
