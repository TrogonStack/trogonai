use serde_json::json;
use trogonai_harness_contracts::{ApprovalPolicy, CallPresentation, ToolRisk, ToolSpec};
use trogonai_harness_types::{ToolActivityKind, ToolName};

use super::*;

fn host_definition(name: &str, provider_executed: bool) -> HostToolDefinition {
    HostToolDefinition {
        spec: ToolSpec {
            name: ToolName::new(name).expect("a tool name"),
            description: "a tool".to_string(),
            input_schema: json!({"type": "object"}),
            risk: ToolRisk::ReadOnly,
            permission_target: Default::default(),
            permission_category: None,
        },
        approval_policy: ApprovalPolicy::Standard,
        requires_approval: !provider_executed,
        available: true,
        provider_executed,
        runs_in_parallel: false,
        execution_policy: trogonai_harness_contracts::HostToolExecutionPolicy::default(),
        advertised: true,
        guidance: None,
        presentation: CallPresentation::new(ToolActivityKind::Command),
        file_mutation: None,
        arguments: crate::argument_mapping::ArgumentMapping::default(),
    }
}

#[test]
fn splits_a_valid_web_search_descriptor_from_ordinary_host_tools() {
    let definitions = vec![host_definition("lookup", false), host_definition("web_search", true)];

    let split = split_host_definitions(definitions).expect("a clean split");

    assert_eq!(split.host.len(), 1);
    assert_eq!(split.host[0].spec.name.as_str(), "lookup");
    assert_eq!(split.provider.len(), 1);
    assert_eq!(split.provider[0].name(), ProviderToolName::WebSearch);
}

#[test]
fn rejects_an_unknown_provider_tool_name() {
    let definitions = vec![host_definition("mystery_search", true)];

    let error = split_host_definitions(definitions).expect_err("an unknown provider tool");

    assert!(matches!(error, SplitError::UnknownProviderTool(_)));
}

#[test]
fn rejects_a_duplicate_provider_tool_name() {
    let definitions = vec![host_definition("web_search", true), host_definition("web_search", true)];

    let error = split_host_definitions(definitions).expect_err("a duplicate provider tool");

    assert!(matches!(error, SplitError::DuplicateProviderTool(name) if name == "web_search"));
}

#[test]
fn rejects_a_name_claimed_by_both_host_and_provider_entries() {
    let definitions = vec![
        host_definition("web_search", false),
        host_definition("web_search", true),
    ];

    let error = split_host_definitions(definitions).expect_err("a name claimed by both groups");

    assert!(matches!(
        error,
        SplitError::MixedHostAndProviderTool(name) if name == "web_search"
    ));
}
