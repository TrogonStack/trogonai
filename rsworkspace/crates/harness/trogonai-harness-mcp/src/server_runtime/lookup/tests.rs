use super::*;
use crate::contract::ServerConfig;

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

#[test]
fn a_server_is_found_by_the_name_it_was_configured_under() {
    let servers = vec![
        server("alpha", ServerState::Ready, &[]),
        server("beta", ServerState::Ready, &[]),
    ];
    assert_eq!(
        find_server(&servers, "beta").map(|server| server.config.name.as_str()),
        Some("beta"),
    );
    assert!(find_server(&servers, "gamma").is_none());
}

#[test]
fn a_tool_name_resolves_to_the_server_that_published_it() {
    let servers = vec![
        server("alpha", ServerState::Ready, &["read"]),
        server("beta", ServerState::Ready, &["write"]),
    ];
    let found = lookup_tool(&servers, "mcp__beta__write", Reach::Listable, false).expect("the tool is published");
    assert_eq!(found.server.config.name, "beta");
    assert_eq!(found.tool.original_name, "write");
}

#[test]
fn nothing_resolves_while_the_catalogs_are_still_being_built() {
    let servers = vec![server("alpha", ServerState::Ready, &["read"])];
    assert!(lookup_tool(&servers, "mcp__alpha__read", Reach::Listable, true).is_none());
}

#[test]
fn a_server_that_just_failed_can_still_be_called_but_not_listed() {
    let servers = vec![server("alpha", ServerState::Failed, &["read"])];
    assert!(lookup_tool(&servers, "mcp__alpha__read", Reach::Listable, false).is_none());
    assert!(lookup_tool(&servers, "mcp__alpha__read", Reach::Callable, false).is_some());
}

#[test]
fn a_server_whose_catalog_may_not_be_served_answers_for_nothing() {
    let mut servers = vec![server("alpha", ServerState::Ready, &["read"])];
    servers[0].connection.tool_catalog.available = false;
    assert!(lookup_tool(&servers, "mcp__alpha__read", Reach::Callable, false).is_none());
}

#[test]
fn a_server_that_was_never_connected_answers_for_nothing() {
    let servers = vec![server("alpha", ServerState::Disconnected, &["read"])];
    assert!(lookup_tool(&servers, "mcp__alpha__read", Reach::Callable, false).is_none());
}

#[test]
fn a_name_a_ready_server_publishes_is_a_tool_that_is_there() {
    let servers = vec![server("docs", ServerState::Ready, &["search"])];
    assert!(futures_executor::block_on(has_tool(
        &servers,
        "mcp__docs__search",
        1,
        false
    )));
    assert!(!futures_executor::block_on(has_tool(
        &servers,
        "mcp__docs__missing",
        1,
        false
    )));
}

#[test]
fn nothing_is_there_while_the_catalogs_are_still_being_built() {
    let servers = vec![server("docs", ServerState::Ready, &["search"])];
    assert!(!futures_executor::block_on(has_tool(
        &servers,
        "mcp__docs__search",
        1,
        true
    )));
}

#[test]
fn a_caller_holding_no_authority_is_told_the_tool_is_not_there() {
    let servers = vec![server("docs", ServerState::Ready, &["search"])];
    assert!(!futures_executor::block_on(has_tool_with_access(
        &servers,
        "mcp__docs__search",
        Access::Disabled,
        1,
        false
    )));
}
