use futures_executor::block_on;
use trogonai_harness_agent::runtime_deps::SurfaceContext;

use super::*;
use trogonai_harness_agent::context_contract::{GatheredContextSnapshot, GatheredContribution};

#[test]
fn the_registry_seam_reaches_the_fixture_through_a_real_acp_context() {
    let (registry, fixture) = test_acp_context_registry();
    let context = init_test_acp_state(registry, PermissionMode::Ask);
    let mut messages = Vec::new();

    block_on(SurfaceContext::append_current(&context, &mut messages));

    assert_eq!(1, fixture.transient_calls());
    assert_eq!(Some(PermissionMode::Ask), fixture.transient_permission_mode());
    assert!(
        messages
            .iter()
            .any(|message| message.content() == Some("ACP registry transient"))
    );
}

#[test]
fn appending_fixed_context_writes_the_static_project_context_through_the_fixture() {
    let (registry, fixture) = test_acp_context_registry();
    let context = init_test_acp_state(registry, PermissionMode::Ask);
    {
        let mut connection = context.handles().connection.borrow_mut();
        connection.context_enabled = true;
        connection.context_snapshot = GatheredContextSnapshot {
            contribution: Some(GatheredContribution {
                provider_id: "project_rules".to_owned(),
                content: "# House rules".to_owned(),
            }),
            ..GatheredContextSnapshot::default()
        };
    }
    let mut messages = Vec::new();

    block_on(SurfaceContext::append_fixed(&context, &mut messages));

    assert_eq!(Some("# House rules".to_owned()), fixture.static_context());
    assert!(
        messages
            .iter()
            .any(|message| message.content() == Some("# House rules"))
    );
}

#[test]
fn gathering_the_default_snapshot_reaches_the_fixture_and_counts_the_call() {
    let (registry, fixture) = test_acp_context_registry();
    let limits = trogonai_harness_config::context_limits::Limits::default();
    let input = InitialContextInput {
        turn: trogonai_harness_agent::context_contract::ContextTurnId::scoped("acp-test", 1),
        workspace_root: std::path::Path::new("/workspace"),
        access_scope: None,
        targets: &[],
        omissions: &[],
        omission_summary: None,
        context_limits: &limits,
        bounded_reconstruction: false,
    };

    let snapshot = block_on(registry.gather_default_snapshot(&input));

    assert_eq!(1, fixture.gather_calls());
    assert_eq!("ACP registry context 1", snapshot.model_visible_text());
}

#[test]
fn unavailable_devbox_for_test_always_answers_unavailable() {
    let outcome = block_on(UnavailableDevboxForTest.execute("ls", "/workspace", &DevboxControl::uninterruptible()));

    assert_eq!(Ok(DevboxOutcome::NotThere), outcome);
}
