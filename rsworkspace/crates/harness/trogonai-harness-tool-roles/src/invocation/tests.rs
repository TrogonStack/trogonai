use super::*;
use crate::ComponentProfile;

fn authority() -> CapabilityAuthority {
    let authority = CapabilityAuthority::new(ComponentProfile::Core);
    authority.grant(Capability::ToolCall).expect("declared");
    authority.set_available(Capability::ToolCall, true).expect("granted");
    authority
}

fn input() -> InvocationInput {
    InvocationInput {
        session: "r-session".into(),
        turn: 7,
        call: Some("q-call".into()),
        workspaces: vec!["primary".into()],
        max_input_bytes: 1024,
        max_result_bytes: 2048,
        deadline_after: None,
    }
}

#[test]
fn validates_values_before_minting() {
    let registry = InvocationRegistry::default();
    let authority = authority();
    let mut invalid = input();
    invalid.session = "../outside".into();
    assert!(matches!(
        registry.begin(invalid, &authority, Capability::ToolCall),
        Err(InvocationError::InvalidIdentity)
    ));

    let mut invalid = input();
    invalid.workspaces = vec!["bad\0workspace".into()];
    assert!(matches!(
        registry.begin(invalid, &authority, Capability::ToolCall),
        Err(InvocationError::InvalidWorkspace)
    ));

    for invalid_workspace in ["../outside", "nested/scope", " scope", "scope "] {
        let mut invalid = input();
        invalid.workspaces = vec![invalid_workspace.into()];
        assert!(matches!(
            registry.begin(invalid, &authority, Capability::ToolCall),
            Err(InvocationError::InvalidWorkspace)
        ));
    }

    let mut invalid = input();
    invalid.max_result_bytes = 0;
    assert!(matches!(
        registry.begin(invalid, &authority, Capability::ToolCall),
        Err(InvocationError::InvalidBudget)
    ));
}

#[test]
fn refuses_unavailable_duplicate_and_replayed_calls() {
    let registry = InvocationRegistry::default();
    let unavailable = CapabilityAuthority::new(ComponentProfile::Core);
    assert!(matches!(
        registry.begin(input(), &unavailable, Capability::ToolCall),
        Err(InvocationError::Unavailable)
    ));

    let authority = authority();
    let first = registry
        .begin(input(), &authority, Capability::ToolCall)
        .expect("first invocation");
    assert!(matches!(
        registry.begin(input(), &authority, Capability::ToolCall),
        Err(InvocationError::Duplicate)
    ));
    drop(first);
    assert!(matches!(
        registry.begin(input(), &authority, Capability::ToolCall),
        Err(InvocationError::Duplicate)
    ));
}

#[test]
fn revocation_and_drop_cancel_work() {
    let registry = InvocationRegistry::default();
    let authority = authority();
    let invocation = registry
        .begin(input(), &authority, Capability::ToolCall)
        .expect("invocation");
    let token = invocation.cancel_token();

    authority.revoke(Capability::ToolCall).expect("declared");
    assert_eq!(invocation.ensure_live(&authority), Err(InvocationError::Revoked));
    drop(invocation);
    assert!(token.is_cancelled());
}

#[test]
fn shutdown_cancels_every_active_invocation() {
    let registry = InvocationRegistry::default();
    let authority = authority();
    let first = registry
        .begin(input(), &authority, Capability::ToolCall)
        .expect("first");
    let mut second_input = input();
    second_input.call = Some("z-call".into());
    let second = registry
        .begin(second_input, &authority, Capability::ToolCall)
        .expect("second");
    let first_token = first.cancel_token();
    let second_token = second.cancel_token();

    registry.shutdown();

    assert!(first_token.is_cancelled());
    assert!(second_token.is_cancelled());
}
