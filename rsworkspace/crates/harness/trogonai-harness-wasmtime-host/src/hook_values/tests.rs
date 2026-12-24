//! Unit tests.

use super::*;

fn registration(name: &str, events: Vec<WitHookEvent>) -> Registration {
    Registration {
        name: name.to_owned(),
        events,
    }
}

fn scope(kind: ScopeKind, root: &str, session: Option<&str>) -> WitScope {
    WitScope {
        kind,
        workspace_root: root.to_owned(),
        session: session.map(str::to_owned),
    }
}

#[test]
fn a_registration_and_a_numbered_subagent_scope_convert() {
    let accepted = registration_from_wit(&registration(
        "guard",
        vec![WitHookEvent::PreToolUse, WitHookEvent::Stop],
    ))
    .expect("registration");
    assert_eq!(accepted.name.as_str(), "guard");
    assert_eq!(accepted.events, vec![HookEvent::PreToolUse, HookEvent::Stop]);

    let numbered = scope_from_wit(&scope(ScopeKind::Subagent(7), "workspace-0", None)).expect("subagent scope");
    assert_eq!(numbered.ordinal(), Some(7));

    let interactive =
        scope_from_wit(&scope(ScopeKind::Interactive, "workspace-0", Some("session"))).expect("interactive scope");
    assert_eq!(interactive.session().map(|id| id.as_str()), Some("session"));
}

#[test]
fn bad_names_events_roots_sessions_and_revisions_are_refused() {
    assert_eq!(
        registration_from_wit(&registration("", vec![WitHookEvent::Stop])).unwrap_err(),
        HookValueError::Name
    );
    assert_eq!(
        registration_from_wit(&registration("has space", vec![WitHookEvent::Stop])).unwrap_err(),
        HookValueError::Name
    );
    assert_eq!(
        registration_from_wit(&registration("guard", vec![])).unwrap_err(),
        HookValueError::Events
    );
    assert_eq!(
        registration_from_wit(&registration("guard", vec![WitHookEvent::Stop, WitHookEvent::Stop])).unwrap_err(),
        HookValueError::Events
    );
    assert_eq!(
        scope_from_wit(&scope(ScopeKind::Ask, "", None)).unwrap_err(),
        HookValueError::Workspace
    );
    assert_eq!(
        scope_from_wit(&scope(ScopeKind::Acp, "workspace-0", Some("../session"))).unwrap_err(),
        HookValueError::Session
    );
    assert_eq!(
        registration_from_wit(&registration(&"a".repeat(129), vec![WitHookEvent::Stop])).unwrap_err(),
        HookValueError::Name
    );

    let input = pre_tool_input("q-call", "read", "{}");
    let accepted = pre_tool_use_from_wit(&input).expect("pre-tool-use");
    assert_eq!(accepted.call.as_str(), "q-call");
    assert_eq!(accepted.tool.as_str(), "read");
    assert!(matches!(
        pre_tool_action_from_wit(&WitPreToolUseAction::Block("no".to_owned())),
        Ok(PreToolUseAction::Block { .. })
    ));

    let mut empty_call = input.clone();
    empty_call.call_id.clear();
    assert_eq!(pre_tool_use_from_wit(&empty_call).unwrap_err(), HookValueError::Call);
    let mut empty_tool = input.clone();
    empty_tool.tool.clear();
    assert_eq!(pre_tool_use_from_wit(&empty_tool).unwrap_err(), HookValueError::Tool);
    assert_eq!(
        pre_tool_action_from_wit(&WitPreToolUseAction::Block("x".repeat(MAX_HOOK_REASON_BYTES + 1))).unwrap_err(),
        HookValueError::Length
    );
    assert_eq!(
        pre_tool_action_from_wit(&WitPreToolUseAction::Rewrite(
            "x".repeat(MAX_HOOK_ARGUMENTS_JSON_BYTES + 1)
        ))
        .unwrap_err(),
        HookValueError::Length
    );
}

fn pre_tool_input(call: &str, tool: &str, arguments: &str) -> WitPreToolUseInput {
    WitPreToolUseInput {
        invocation: bindings::trogonstack::trogonai_hook::types::Invocation {
            scope: scope(ScopeKind::Subagent(3), "workspace-0", Some("session")),
            turn: Some(4),
        },
        step: 1,
        call_id: call.to_owned(),
        tool: tool.to_owned(),
        arguments_json: arguments.to_owned(),
    }
}
