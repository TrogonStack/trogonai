//! Unit tests for the `ask::subagent_registry` module.

use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_tooling::Registry;

use super::*;
use crate::ask::subagent_provider::AskSubagentProvider;

#[test]
fn register_subagent_tool_adds_the_shipped_subagent_name() {
    let mut registry = Registry::new();
    register_native_subagent_tool(&mut registry, AskSubagentProvider::<OfflineTransport>::new(), false);
    assert!(registry.tools().any(|tool| tool.spec().name.as_str() == "subagent"));
}

fn subagent_schema(worktrees: bool) -> String {
    let mut registry = Registry::new();
    register_native_subagent_tool(&mut registry, AskSubagentProvider::<OfflineTransport>::new(), worktrees);
    registry
        .tools()
        .find(|tool| tool.spec().name.as_str() == "subagent")
        .expect("the subagent tool")
        .spec()
        .input_schema
        .to_string()
}

#[test]
fn the_isolation_field_is_offered_only_when_worktrees_are_allowed() {
    assert!(subagent_schema(true).contains("\"isolation\""));
    assert!(!subagent_schema(false).contains("\"isolation\""));
}

#[test]
fn register_native_subagent_tool_registers_exactly_one_subagent_tool() {
    let mut registry = Registry::new();
    register_native_subagent_tool(&mut registry, AskSubagentProvider::<OfflineTransport>::new(), false);
    let count = registry
        .tools()
        .filter(|tool| tool.spec().name.as_str() == "subagent")
        .count();
    assert_eq!(count, 1);
}

#[test]
#[should_panic(expected = "distinct shipped name")]
fn registering_subagent_twice_on_one_registry_fails() {
    let mut registry = Registry::new();
    register_native_subagent_tool(&mut registry, AskSubagentProvider::<OfflineTransport>::new(), false);
    register_native_subagent_tool(&mut registry, AskSubagentProvider::<OfflineTransport>::new(), false);
}
