#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Bounded MCP catalogs admitted through the public child authority API.
use trogonai_harness_contracts::{SessionGrant, pattern::GlobPattern};
use trogonai_harness_mcp::access_policy::{ServerIdentity, ToolIdentity, View, authority_generation};
use trogonai_harness_mcp::contract::{ConfigScope, ConfigSource};
use trogonai_harness_subagent::limits::MAX_ADMISSION_ITEMS;
use trogonai_harness_subagent::{AdmissionInput, AdmissionSnapshot};
use trogonai_harness_subagent::{admission::AdmissionError, limits};

#[test]
fn a_catalog_of_257_tools_is_admitted() {
    let mut input = AdmissionInput::new("parent", "child", "model");
    input.integration_names = (0..257).map(|index| format!("mcp_docs_tool_{index}")).collect();
    let admission = AdmissionSnapshot::captured(input).expect("a valid bounded MCP catalog admits a child");
    assert_eq!(admission.integration_names.len(), 257);
}

fn captured_catalog(count: usize) -> AdmissionInput {
    let mut input = AdmissionInput::new("parent", "child", "model");
    input.integration_names = (0..count).map(|index| format!("mcp_docs_tool_{index}")).collect();
    let view = View {
        runtime_generation: 1,
        owner_id: "child".to_owned(),
        parent_id: "parent".to_owned(),
        features_visible: false,
        servers: vec![ServerIdentity {
            authority_id: 0,
            name: "docs".to_owned(),
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            connection_generation: 1,
            catalog_generation: 1,
            auth_generation: 0,
        }],
        tools: input
            .integration_names
            .iter()
            .map(|name| ToolIdentity {
                name: name.clone(),
                server_name: "docs".to_owned(),
            })
            .collect(),
    };
    input.authority_generation = authority_generation(&view).get();
    input.mcp_view = Some(view);
    input
}

#[test]
fn typed_aliases_match_the_captured_catalog_authority() {
    let admission = AdmissionSnapshot::captured(captured_catalog(257)).expect("bounded catalog");
    let alias: &trogonai_harness_types::ToolName = &admission.integration_names[256];
    assert_eq!(alias.as_str(), "mcp_docs_tool_256");
    assert_eq!(admission.mcp_view.as_ref().expect("view").tools.len(), 257);
}

#[test]
fn ordinary_tools_rules_and_grants_keep_their_independent_item_bound() {
    let mut input = captured_catalog(257);
    input.tool_names = (0..=MAX_ADMISSION_ITEMS).map(|index| format!("tool_{index}")).collect();
    assert_eq!(
        AdmissionSnapshot::captured(input),
        Err(AdmissionError::TooManyAdmissionItems)
    );
    let mut input = captured_catalog(257);
    input.grants = (0..=MAX_ADMISSION_ITEMS)
        .map(|_| SessionGrant::new(GlobPattern::new("read"), GlobPattern::new("**")))
        .collect();
    assert_eq!(
        AdmissionSnapshot::captured(input),
        Err(AdmissionError::TooManyAdmissionItems)
    );
    let mut input = captured_catalog(257);
    input.rules = trogonai_harness_permissions::rule::PermissionRuleSet::new(
        (0..=MAX_ADMISSION_ITEMS)
            .map(|_| {
                trogonai_harness_permissions::rule::PermissionRule::new(
                    "read",
                    "**",
                    trogonai_harness_contracts::PermissionAction::Deny,
                )
            })
            .collect(),
    );
    assert_eq!(
        AdmissionSnapshot::captured(input),
        Err(AdmissionError::TooManyAdmissionItems)
    );
}

#[test]
fn malformed_oversized_duplicate_and_excess_catalog_aliases_are_rejected() {
    for alias in [
        String::new(),
        "mcp_bad\0tool".to_owned(),
        "tool space".to_owned(),
        "x".repeat(trogonai_harness_mcp::tool_names::MAX_TOOL_NAME_BYTES + 1),
    ] {
        let mut input = AdmissionInput::new("parent", "child", "model");
        input.integration_names = vec![alias];
        assert_eq!(
            AdmissionSnapshot::captured(input),
            Err(AdmissionError::InvalidAdmissionItem)
        );
    }
    let mut duplicate = AdmissionInput::new("parent", "child", "model");
    duplicate.integration_names = vec!["mcp_docs_read".to_owned(); 2];
    assert_eq!(
        AdmissionSnapshot::captured(duplicate),
        Err(AdmissionError::InvalidAdmissionItem)
    );
    let mut oversized = AdmissionInput::new("parent", "child", "model");
    oversized.integration_names = (0..=trogonai_harness_subagent::limits::MAX_ADMISSION_MCP_TOOLS)
        .map(|index| format!("mcp_docs_{index}"))
        .collect();
    assert_eq!(
        AdmissionSnapshot::captured(oversized),
        Err(AdmissionError::TooManyAdmissionItems)
    );
}

#[test]
fn catalog_bytes_servers_membership_and_generations_remain_bounded() {
    let mut generation = captured_catalog(257);
    generation.authority_generation = 0;
    assert_eq!(
        AdmissionSnapshot::captured(generation),
        Err(AdmissionError::InvalidAdmissionItem)
    );
    let mut membership = captured_catalog(257);
    membership.integration_names[256] = "mcp_other_tool".to_owned();
    assert_eq!(
        AdmissionSnapshot::captured(membership),
        Err(AdmissionError::InvalidAdmissionItem)
    );
    let mut servers = captured_catalog(257);
    let view = servers.mcp_view.as_mut().expect("view");
    view.servers = (0..=trogonai_harness_subagent::limits::MAX_ADMISSION_MCP_SERVERS)
        .map(|index| trogonai_harness_mcp::access_policy::ServerIdentity {
            authority_id: 0,
            name: format!("server_{index}"),
            ..view.servers[0].clone()
        })
        .collect();
    servers.authority_generation = trogonai_harness_mcp::access_policy::authority_generation(view).get();
    assert_eq!(
        AdmissionSnapshot::captured(servers),
        Err(AdmissionError::TooManyAdmissionItems)
    );
    let mut bytes = captured_catalog(4096);
    let view = bytes.mcp_view.as_mut().expect("view");
    view.servers[0].name = "s".repeat(trogonai_harness_subagent::limits::MAX_ADMISSION_ITEM_BYTES);
    for tool in &mut view.tools {
        tool.server_name.clone_from(&view.servers[0].name);
    }
    bytes.authority_generation = trogonai_harness_mcp::access_policy::authority_generation(view).get();
    assert_eq!(
        AdmissionSnapshot::captured(bytes),
        Err(AdmissionError::InvalidAdmissionItem)
    );
}

#[test]
fn catalog_item_boundaries_accept_valid_limits_and_reject_the_next_item() {
    let mut input = AdmissionInput::new("parent", "child", "model");
    input.integration_names = (0..limits::MAX_ADMISSION_MCP_TOOLS)
        .map(|index| format!("mcp_{index}"))
        .collect();
    assert_eq!(
        AdmissionSnapshot::captured(input).unwrap().integration_names.len(),
        limits::MAX_ADMISSION_MCP_TOOLS
    );
    let mut input = AdmissionInput::new("parent", "child", "model");
    input.integration_names = vec!["x".repeat(trogonai_harness_mcp::tool_names::MAX_TOOL_NAME_BYTES)];
    assert!(AdmissionSnapshot::captured(input).is_ok());
    let mut input = captured_catalog(0);
    let view = input.mcp_view.as_mut().unwrap();
    view.servers = (0..limits::MAX_ADMISSION_MCP_SERVERS)
        .map(|index| trogonai_harness_mcp::access_policy::ServerIdentity {
            authority_id: 0,
            name: format!("server_{index}"),
            ..view.servers[0].clone()
        })
        .collect();
    input.authority_generation = trogonai_harness_mcp::access_policy::authority_generation(view).get();
    assert!(AdmissionSnapshot::captured(input.clone()).is_ok());
    input.mcp_view.as_mut().unwrap().servers[1].name = "server_0".to_owned();
    input.authority_generation =
        trogonai_harness_mcp::access_policy::authority_generation(input.mcp_view.as_ref().unwrap()).get();
    assert_eq!(
        AdmissionSnapshot::captured(input),
        Err(AdmissionError::InvalidAdmissionItem)
    );
}

#[test]
fn aggregate_catalog_byte_bound_is_checked_at_the_exact_boundary() {
    let mut input = captured_catalog(2048);
    let view = input.mcp_view.as_mut().unwrap();
    let names_bytes = input.integration_names.iter().map(String::len).sum::<usize>() * 2;
    let fixed = names_bytes + view.owner_id.len() + view.parent_id.len();
    // The same server identity occurs in the server table and each tool identity.
    let remaining = limits::MAX_ADMISSION_MCP_BYTES - fixed;
    let short_length = remaining / 2050;
    let long_count = remaining % 2050;
    assert!(short_length < limits::MAX_ADMISSION_ITEM_BYTES);
    view.servers = vec![
        trogonai_harness_mcp::access_policy::ServerIdentity {
            authority_id: 0,
            name: "a".repeat(short_length),
            ..view.servers[0].clone()
        },
        trogonai_harness_mcp::access_policy::ServerIdentity {
            authority_id: 0,
            name: "b".repeat(short_length + 1),
            ..view.servers[0].clone()
        },
    ];
    // One long name is already present in the server table.
    for (index, tool) in view.tools.iter_mut().enumerate() {
        tool.server_name
            .clone_from(&view.servers[usize::from(index < long_count - 1)].name);
    }
    input.authority_generation = trogonai_harness_mcp::access_policy::authority_generation(view).get();
    assert!(AdmissionSnapshot::captured(input.clone()).is_ok());
    let view = input.mcp_view.as_mut().unwrap();
    view.tools[long_count].server_name.clone_from(&view.servers[1].name);
    input.authority_generation = trogonai_harness_mcp::access_policy::authority_generation(view).get();
    assert_eq!(
        AdmissionSnapshot::captured(input),
        Err(AdmissionError::InvalidAdmissionItem)
    );
}
