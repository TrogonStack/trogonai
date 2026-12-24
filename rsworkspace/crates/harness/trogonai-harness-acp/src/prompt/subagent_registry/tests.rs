use trogonai_harness_tooling::Registry;

use crate::prompt::subagent_provider::AcpSubagentProvider;

use super::*;

#[test]
fn the_isolation_field_is_offered_only_when_worktrees_are_allowed() {
    let schema = |worktrees| {
        let mut registry = Registry::new();
        register_subagent_tool(&mut registry, AcpSubagentProvider::new(), worktrees).expect("a fresh registry");
        registry
            .tools()
            .find(|tool| tool.spec().name.as_str() == "subagent")
            .expect("the subagent tool")
            .spec()
            .input_schema
            .to_string()
    };
    assert!(schema(true).contains("\"isolation\""));
    assert!(!schema(false).contains("\"isolation\""));
}

#[test]
fn register_subagent_tool_adds_the_shipped_subagent_name() {
    let mut registry = Registry::new();
    register_subagent_tool(&mut registry, AcpSubagentProvider::new(), false).expect("a fresh registry");
    assert!(registry.tools().any(|tool| tool.spec().name.as_str() == "subagent"));
}

#[test]
fn register_subagent_tool_is_idempotent_for_a_fresh_registry() {
    let mut registry = Registry::new();
    register_subagent_tool(&mut registry, AcpSubagentProvider::new(), false).expect("a fresh registry");
    let count = registry
        .tools()
        .filter(|tool| tool.spec().name.as_str() == "subagent")
        .count();
    assert_eq!(count, 1);
}

#[test]
fn registering_subagent_twice_on_one_registry_fails() {
    let mut registry = Registry::new();
    let provider: std::sync::Arc<dyn trogonai_harness_subagent::SubagentProvider> = AcpSubagentProvider::new();
    register_subagent_tool(&mut registry, std::sync::Arc::clone(&provider), false).expect("a fresh registry");
    assert!(matches!(
        register_subagent_tool(&mut registry, provider, false),
        Err(trogonai_harness_tooling::RegistryError::DuplicateName(_))
    ));
}
