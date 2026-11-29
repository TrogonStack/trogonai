use super::*;
use crate::contract::ServerConfig;
use crate::server_runtime::catalog::{McpTool, ServerCapabilities, ServerState};

fn server(name: &str, state: ServerState, tools: &[&str]) -> McpServer {
    let mut server = McpServer::configured(ServerConfig {
        name: name.to_owned(),
        ..ServerConfig::default()
    });
    server.state = state;
    server.connection.tool_catalog.available = true;
    server.connection.tool_catalog.tools = tools
        .iter()
        .map(|tool| McpTool {
            server_name: name.to_owned(),
            original_name: (*tool).to_owned(),
            prefixed_name: format!("mcp__{name}__{tool}"),
            title: None,
            description: String::new(),
            input_schema_json: "{}".to_owned(),
            output_schema_json: None,
            icons_json: None,
            annotations_json: None,
            metadata_json: None,
            tags: Vec::new(),
            search_text: String::new(),
            server_instructions: None,
        })
        .collect();
    server
}

fn viewer() -> Viewer<'static> {
    Viewer {
        owner_id: "session",
        parent_id: "",
        features_visible: false,
    }
}

#[test]
fn every_tool_a_ready_server_publishes_is_named() {
    let servers = vec![
        server("docs", ServerState::Ready, &["search"]),
        server("wiki", ServerState::Failed, &["read"]),
    ];
    assert_eq!(
        snapshot_tool_names(&servers, &NothingRevoked, false),
        ["mcp__docs__search"]
    );
}

#[test]
fn nothing_is_named_while_the_catalogs_are_still_being_built() {
    let servers = vec![server("docs", ServerState::Ready, &["search"])];
    assert!(snapshot_tool_names(&servers, &NothingRevoked, true).is_empty());
}

#[test]
fn a_tool_policy_revoked_outright_is_not_named() {
    let servers = vec![server("docs", ServerState::Ready, &["search", "fetch"])];
    assert_eq!(
        snapshot_tool_names(&servers, &Revoking("mcp__docs__search"), false),
        ["mcp__docs__fetch"]
    );
}

#[test]
fn a_view_names_the_servers_the_tools_it_carries_came_from() {
    let servers = vec![server("docs", ServerState::Ready, &["search"])];
    let view = snapshot_access_view(&servers, viewer(), &NothingRevoked, 4);
    assert_eq!(view.runtime_generation, 4);
    assert_eq!(view.owner_id, "session");
    assert_eq!(view.servers.len(), 1);
    assert_eq!(view.servers[0].name, "docs");
    assert_eq!(view.tools.len(), 1);
    assert_eq!(view.tools[0].server_name, "docs");
}

#[test]
fn a_server_with_nothing_the_caller_may_reach_is_left_out() {
    let servers = vec![server("docs", ServerState::Ready, &["search"])];
    let view = snapshot_access_view(&servers, viewer(), &Revoking("mcp__docs__search"), 4);
    assert!(view.servers.is_empty());
    assert!(view.tools.is_empty());
}

#[test]
fn a_server_offering_features_is_named_even_with_no_tools_left() {
    let mut servers = vec![server("docs", ServerState::Ready, &["search"])];
    servers[0].connection.capabilities = ServerCapabilities {
        prompts: true,
        ..ServerCapabilities::default()
    };
    let mut viewer = viewer();
    viewer.features_visible = true;
    let view = snapshot_access_view(&servers, viewer, &Revoking("mcp__docs__search"), 4);
    assert_eq!(view.servers.len(), 1);
    assert!(view.tools.is_empty());
}
