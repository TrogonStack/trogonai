use super::*;
use crate::engine;

fn granted() -> InvocationAdapter {
    let adapter = InvocationAdapter::new(ComponentProfile::Core);
    adapter.authority.grant(Capability::ToolCall).expect("declared");
    adapter
        .authority
        .set_available(Capability::ToolCall, true)
        .expect("granted");
    adapter
}

fn input() -> InvocationInput {
    InvocationInput {
        session: "r-session".into(),
        turn: 7,
        call: Some("q-call".into()),
        workspaces: vec!["primary".into()],
        max_input_bytes: 1024,
        max_result_bytes: 2048,
        deadline_after: Some(Duration::from_secs(5)),
    }
}

#[test]
fn releasing_a_cancelled_tool_call_preserves_prior_invocations() {
    let mut adapter = granted();
    let prior = adapter.begin(input(), Capability::ToolCall).unwrap();
    let mut current_input = input();
    current_input.turn += 1;
    current_input.call = Some("current-call".into());
    let current = adapter.begin(current_input, Capability::ToolCall).unwrap();
    let authority = adapter.prove_tool(&current, "read_file").unwrap();
    adapter.release_tool_call(current, authority);
    assert_eq!(adapter.resource_count(), 1);
    assert_eq!(adapter.read_info(&prior).unwrap().call.unwrap().value, "q-call");
    assert!(!adapter.is_cancelled(&prior).unwrap());
    adapter.drop_call(prior).unwrap();
    assert_eq!(adapter.resource_count(), 0);
}

#[test]
fn a_released_invocation_traps_the_guest_call_instead_of_panicking_the_host() {
    let mut adapter = granted();
    let call = adapter.begin(input(), Capability::ToolCall).expect("mint");
    let authority = adapter.prove_tool(&call, "read_file").expect("prove");
    let (call_rep, authority_rep) = (call.rep(), authority.rep());
    adapter.release_tool_call(call, authority);

    assert!(invocation_context::HostInvocation::info(&mut adapter, Resource::new_own(call_rep)).is_err());
    assert!(invocation_context::HostInvocation::cancelled(&mut adapter, Resource::new_own(call_rep)).is_err());
    assert!(invocation_context::HostToolAuthority::valid(&mut adapter, Resource::new_own(authority_rep)).is_err());
}

#[test]
fn a_guest_cannot_mint_a_malformed_invocation() {
    let mut adapter = granted();
    let mut invalid = input();
    invalid.workspaces = vec!["../outside".into()];
    assert!(matches!(
        adapter.begin(invalid, Capability::ToolCall),
        Err(InvocationError::InvalidWorkspace)
    ));
}

#[test]
fn minted_resources_carry_identity_scope_budget_and_cancellation() {
    let mut adapter = granted();
    let call = adapter.begin(input(), Capability::ToolCall).expect("mint");
    let info =
        invocation_context::HostInvocation::info(&mut adapter, Resource::new_own(call.rep())).expect("live invocation");
    assert_eq!(info.session.value, "r-session");
    assert_eq!(info.turn.value, 7);
    assert_eq!(info.call.expect("call").value, "q-call");
    assert_eq!(info.workspaces[0].value, "primary");
    assert_eq!(info.limits.max_input_bytes, 1024);
    assert_eq!(info.limits.max_result_bytes, 2048);
    assert!(info.limits.deadline_monotonic_nanos.is_some());

    let catalog = adapter.read_capabilities(&call).expect("catalog");
    let tool_call = catalog
        .operations
        .iter()
        .find(|state| state.operation == wit_types::Capability::ToolCall)
        .expect("tool-call state");
    assert!(tool_call.granted && tool_call.available);
    assert!(!adapter.is_cancelled(&call).expect("cancelled"));
    adapter.cancel_call(&call).expect("cancel");
    assert!(adapter.is_cancelled(&call).expect("cancelled"));
}

#[test]
fn a_cancelled_caller_is_heard_without_cancelling_the_invocation_first() {
    let caller = CancelToken::new();
    let mut adapter = granted();
    adapter.set_cancellation(caller.clone());
    let call = adapter.begin(input(), Capability::ToolCall).expect("mint");
    assert!(!adapter.is_cancelled(&call).expect("cancelled"));
    caller.cancel();
    assert!(adapter.is_cancelled(&call).expect("cancelled"));
    assert!(!adapter.cancel_token(&call).expect("live").is_cancelled());
}

#[test]
fn tool_authority_is_single_use_and_bound_to_the_invocation() {
    let mut adapter = granted();
    let call = adapter.begin(input(), Capability::ToolCall).expect("mint");
    assert!(matches!(
        adapter.prove_tool(&call, ""),
        Err(InvocationError::InvalidIdentity)
    ));
    let authority = adapter.prove_tool(&call, "read_file").expect("proof");
    assert_eq!(adapter.authority_proof(&authority).expect("proof").call, "q-call");
    assert!(adapter.authority_proof(&authority).expect("proof").valid);
    adapter.consume(&authority).expect("first use");
    assert!(!adapter.authority_proof(&authority).expect("proof").valid);
    assert!(matches!(adapter.consume(&authority), Err(InvocationError::Duplicate)));
}

#[test]
fn dropping_the_resource_cancels_the_invocation() {
    let mut adapter = granted();
    let call = adapter.begin(input(), Capability::ToolCall).expect("mint");
    let token = adapter.minted(&call).expect("live").invocation.cancel_token();
    adapter.drop_call(call).expect("drop");
    assert!(token.is_cancelled());
}

#[test]
fn the_role_adapter_links_invocation_context() {
    let engine = engine().expect("engine");
    let mut role = wasmtime::component::Linker::new(&engine);
    add_to_linker(&mut role).expect("role adapter links");
}
