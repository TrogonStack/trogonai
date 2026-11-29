use super::*;
use futures_executor::block_on;
fn native_runtime() -> SessionRuntime<trogonai_harness_host::memory::OfflineTransport> {
    let runtime = super::tests::runtime();
    {
        let state = block_on(runtime.state.lock());
        state.connection.borrow_mut().subagent_store = Some(
            crate::prompt::subagent_test_support::test_subagent_session_store(&state.host.clock, &state.host.timer),
        );
    }
    runtime
}
#[test]
fn child_binding_refuses_a_closed_session_before_issuing_a_family() {
    let runtime = native_runtime();
    runtime.close();
    assert!(
        block_on(runtime.into_child_turn(
            TurnId::new(1),
            &ModelId::new("rust/test1").unwrap(),
            Default::default(),
            &Default::default(),
            &Default::default(),
            &Default::default()
        ))
        .is_err()
    );
}
#[test]
fn child_binding_refuses_an_admitted_parent_prompt() {
    let runtime = native_runtime();
    let (_, task) = block_on(runtime.prompt("parent", "hello", &[]));
    assert!(task.is_some());
    assert!(
        block_on(runtime.into_child_turn(
            TurnId::new(1),
            &ModelId::new("rust/test1").unwrap(),
            Default::default(),
            &Default::default(),
            &Default::default(),
            &Default::default()
        ))
        .is_err()
    );
    drop(task);
}
#[test]
fn dropping_the_unique_child_binding_clears_provider_and_permission_waiters() {
    let runtime = native_runtime();
    let cancellation = runtime.cancellation_handle();
    let outbound = cancellation.outbound.clone();
    let binding = block_on(runtime.into_child_turn(
        TurnId::new(1),
        &ModelId::new("rust/test1").unwrap(),
        Default::default(),
        &Default::default(),
        &Default::default(),
        &Default::default(),
    ))
    .unwrap();
    let provider = binding.provider();
    assert!(provider.has_bound_turn());
    let request = outbound.begin_permission_request().unwrap();
    drop(binding);
    assert!(!provider.has_bound_turn());
    assert!(cancellation.closed.get());
    assert_eq!(
        block_on(outbound.await_permission_decision(request)),
        trogonai_harness_permissions::PromptAnswer::Deny
    );
}
#[test]
fn unwinding_the_unique_child_binding_clears_its_provider() {
    let runtime = native_runtime();
    let binding = block_on(runtime.into_child_turn(
        TurnId::new(1),
        &ModelId::new("rust/test1").unwrap(),
        Default::default(),
        &Default::default(),
        &Default::default(),
        &Default::default(),
    ))
    .unwrap();
    let provider = binding.provider();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _binding = binding;
        panic!("binding unwind");
    }));
    assert!(result.is_err());
    assert!(!provider.has_bound_turn());
}
