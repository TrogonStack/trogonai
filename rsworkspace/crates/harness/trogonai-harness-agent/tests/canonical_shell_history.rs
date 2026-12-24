//! Compatibility projections preserve the flat shell history contract.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use trogonai_harness_tooling::Registry;
use trogonai_harness_types::chat::ProviderReplay;
use trogonai_harness_types::chat::ResolvedDisplayTarget;
use trogonai_harness_types::{Message, ModelId, ProviderId, ProviderSelection, ToolCall, ToolCallId, ToolName};

fn call(name: &str, arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("shell-call").unwrap(),
        ToolName::new(name).unwrap(),
        arguments.to_owned(),
    )
}

/// The registry-free projection in `trogonai-harness-text`, bound the way a
/// registry holding only the shell binds it.
fn registry_free_projection(source: &[Message], selection: &ProviderSelection) -> Option<Vec<Message>> {
    trogonai_harness_text::tool_history_projection::project_terminal_request_messages(
        true,
        true,
        source,
        |name| name == "shell",
        selection,
        |replay, _, _, _| Ok::<_, std::io::Error>(Some(replay.clone())),
    )
    .unwrap()
}

#[test]
fn exported_history_projections_keep_flat_calls_and_unwrap_only_legacy_objects() {
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "the shell retains its native terminal owner seam"
    )]
    let registry = Registry::new()
        .with(Arc::new(trogonai_harness_tools::shell::ShellTool::new()))
        .unwrap();
    let selection = ProviderSelection {
        provider: ProviderId::Gateway,
        model: ModelId::new("rust/fixture1").unwrap(),
    };
    for arguments in [
        r#"{"action":"run","command":"printf canonical"}"#,
        r#"{"action":"interact","session_id":"shell-r","chars":"hello"}"#,
        r#"{"action":"stop","session_id":"shell-r"}"#,
        r#"{"session_id":"shell-r"}"#,
        r#"{"request":{"action":"run"},"command":"ambiguous"}"#,
        r#"{"request":"malformed"}"#,
    ] {
        let source = vec![Message::assistant(None, vec![call("shell", arguments)])];
        assert!(
            trogonai_harness_agent::tool_history_projection::project_terminal_request_messages(
                &registry, true, &source, &selection
            )
            .unwrap()
            .is_none()
        );
        assert!(registry_free_projection(&source, &selection).is_none());
        assert!(trogonai_harness_text::project_terminal_request_arguments(arguments).is_none());
    }
    for (name, arguments) in [
        ("shell", r#"{"request":{"action":"run","command":"printf canonical"}}"#),
        ("terminal", r#"{"action":"exec","command":"printf canonical"}"#),
    ] {
        let source = vec![Message::assistant(None, vec![call(name, arguments)])];
        for projected in [
            trogonai_harness_agent::tool_history_projection::project_terminal_request_messages(
                &registry, true, &source, &selection,
            )
            .unwrap()
            .unwrap(),
            registry_free_projection(&source, &selection).unwrap(),
        ] {
            let projected_call = &projected[0].tool_calls()[0];
            assert_eq!(projected_call.name.as_str(), "shell");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&projected_call.arguments_json).unwrap(),
                serde_json::json!({"action":"run","command":"printf canonical"})
            );
            assert_eq!(projected_call.id, source[0].tool_calls()[0].id);
        }
        assert_eq!(source[0].tool_calls()[0].arguments_json, arguments);
    }
}

#[test]
fn canonical_intake_preserves_explicit_invalid_unknown_and_provider_evidence() {
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "the shell retains its native terminal owner seam"
    )]
    let registry = Registry::new()
        .with(Arc::new(trogonai_harness_tools::shell::ShellTool::new()))
        .unwrap()
        .with(Arc::new(trogonai_harness_tools::shell::ShellTool::new().session()))
        .unwrap();
    for arguments in [
        r#"{"action":"run","command":"true"}"#,
        r#"{"action":null,"command":"true"}"#,
        r#"{"session_id":"shell-r"}"#,
        r#"{"command":"true","session_id":"shell-r"}"#,
        r#"{"command":42}"#,
        r#"{"command":"true","yield_time_ms":-1}"#,
        r#"{"request":{"command":"true"}}"#,
        r#"{"command":"true","command":"false"}"#,
        r#"{"command":"truncated"#,
    ] {
        let original = call("shell", arguments);
        assert!(
            registry.canonical_call(&original).is_none(),
            "must preserve {arguments}"
        );
        assert_eq!(original.arguments_json, arguments);
    }
    assert!(
        registry
            .canonical_call(&call("unknown", r#"{"command":"true"}"#))
            .is_none()
    );
    let provider = ToolCall::provider_executed(
        ToolCallId::new("provider").unwrap(),
        ToolName::new("shell").unwrap(),
        r#"{"command":"true"}"#.to_owned(),
        "raw result".to_owned(),
    );
    assert!(registry.canonical_call(&provider).is_none());
    assert_eq!(provider.provider_result(), Some("raw result"));
    assert!(
        registry
            .canonical_call(&call("shell", r#"{"command":"true","tty":true,"cwd":"/work"}"#))
            .is_none(),
        "shell takes no tty"
    );
    let original = call(
        "shell_session",
        r#"{"command":"true","tty":true,"reload":true,"cwd":"/work"}"#,
    )
    .announced_as(ToolCallId::new("provisional").unwrap());
    let normalized = registry.canonical_call(&original).unwrap();
    assert_eq!(normalized.provisional_id, original.provisional_id);
    assert_eq!(normalized.id, original.id);
    assert_eq!(normalized.provenance, original.provenance);
    assert!(registry.canonical_call(&normalized).is_none());
    let mut expected: serde_json::Value = serde_json::from_str(&original.arguments_json).unwrap();
    expected["action"] = serde_json::json!("run");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&normalized.arguments_json).unwrap(),
        expected
    );
}

#[expect(
    clippy::arc_with_non_send_sync,
    reason = "the shell retains its native terminal owner seam"
)]
fn projection_registry() -> Registry {
    Registry::new()
        .with(Arc::new(trogonai_harness_tools::shell::ShellTool::new()))
        .unwrap()
}

#[test]
fn compatibility_projection_preserves_rewritten_and_collateral_call_identity() {
    let registry = projection_registry();
    let route = ProviderSelection {
        provider: ProviderId::Gateway,
        model: ModelId::new("rust/fixture1").unwrap(),
    };
    let original = ToolCall::provider_executed(
        ToolCallId::new("wrapped").unwrap(),
        ToolName::new("shell").unwrap(),
        r#"{"request":{"action":"run","command":"true"}}"#.to_owned(),
        "provider-owned result".to_owned(),
    )
    .announced_as(ToolCallId::new("early-wrapped").unwrap())
    .displayed_as(ResolvedDisplayTarget::new("wrapped target"));
    let collateral = ToolCall::provider_executed(
        ToolCallId::new("collateral").unwrap(),
        ToolName::new("other").unwrap(),
        r#"{"unfinished"#.to_owned(),
        "unrelated provider result".to_owned(),
    )
    .announced_as(ToolCallId::new("early-collateral").unwrap())
    .displayed_as(ResolvedDisplayTarget::new("collateral target"));
    let source = vec![Message::assistant(None, vec![original.clone(), collateral.clone()])];
    let mut expected = original;
    expected.arguments_json = r#"{"action":"run","command":"true"}"#.to_owned();
    for projected in [
        trogonai_harness_agent::tool_history_projection::project_terminal_request_messages(
            &registry, true, &source, &route,
        )
        .unwrap()
        .unwrap(),
        registry_free_projection(&source, &route).unwrap(),
    ] {
        assert_eq!(projected[0].tool_calls(), &[expected.clone(), collateral.clone()]);
    }
    assert_eq!(source[0].tool_calls()[1], collateral);
}

#[test]
fn compatibility_projection_invalidates_same_count_replay_on_each_provider_route() {
    struct Binding;
    impl trogonai_harness_types::provider::ConfiguredProviderRegistry for Binding {
        fn binding_identity(&self, id: &str) -> Option<[u8; 32]> {
            (id == "fixture").then_some([7; 32])
        }
    }
    let registry = projection_registry();
    for provider in [
        ProviderId::Gateway,
        ProviderId::parse("fixture").unwrap().bind(&Binding).unwrap(),
    ] {
        let route = ProviderSelection {
            provider,
            model: ModelId::new("rust/fixture1").unwrap(),
        };
        let replay = ProviderReplay {
            source: route.clone(),
            parts_json: r#"[{"type":"tool-call","toolCallId":"shell-call","toolName":"shell","input":{"request":{"action":"run","command":"true"}},"providerMetadata":{"fixture":{"opaque":"wrapped-signature"}}}]"#.to_owned(),
        };
        assert!(replay.matches(&route));
        let source = vec![Message::Assistant {
            content: None,
            tool_calls: vec![call("shell", r#"{"request":{"action":"run","command":"true"}}"#)],
            provider_replay: Some(replay.clone()),
            standalone_response: false,
        }];
        let projections = [
            trogonai_harness_agent::tool_history_projection::project_terminal_request_messages(
                &registry, true, &source, &route,
            )
            .unwrap()
            .unwrap(),
            registry_free_projection(&source, &route).unwrap(),
        ];
        for projected in projections {
            assert_eq!(projected[0].tool_calls()[0].id, source[0].tool_calls()[0].id);
            assert_eq!(
                projected[0].tool_calls()[0].arguments_json,
                r#"{"action":"run","command":"true"}"#
            );
            assert!(
                projected[0].provider_replay().is_none(),
                "argument rewrite must invalidate old opaque metadata for {}",
                route.provider.label()
            );
            let mut unchanged = projected;
            if let Message::Assistant { provider_replay, .. } = &mut unchanged[0] {
                *provider_replay = Some(replay.clone());
            }
            assert!(
                trogonai_harness_agent::tool_history_projection::project_terminal_request_messages(
                    &registry, true, &unchanged, &route
                )
                .unwrap()
                .is_none()
            );
            assert!(registry_free_projection(&unchanged, &route).is_none());
            assert_eq!(unchanged[0].provider_replay(), Some(&replay));
        }
        assert_eq!(source[0].provider_replay(), Some(&replay));
    }
}
