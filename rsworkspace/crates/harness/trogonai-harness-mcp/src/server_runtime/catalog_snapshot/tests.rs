use super::*;
use crate::contract::ServerConfig;
use crate::server_runtime::access_view::NothingRevoked;
use crate::server_runtime::catalog::{McpTool, ServerCapabilities};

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
fn a_failed_server_answers_for_a_call_but_not_for_a_listing() {
    let snapshot = CatalogSnapshot::of_servers(&[server("docs", ServerState::Failed, &["search"])], 4, false);

    assert!(snapshot.has_tool("mcp__docs__search", Reach::Callable));
    assert!(!snapshot.has_tool("mcp__docs__search", Reach::Listable));
}

#[test]
fn nothing_is_published_while_the_catalogs_are_still_being_built() {
    let snapshot = CatalogSnapshot::of_servers(&[server("docs", ServerState::Ready, &["search"])], 4, true);

    assert!(!snapshot.has_tool("mcp__docs__search", Reach::Callable));
    assert!(snapshot.tool_names(&NothingRevoked).is_empty());
}

#[test]
fn an_authority_is_captured_against_whatever_was_published_when_it_was_taken() {
    let snapshot = CatalogSnapshot::of_servers(&[server("docs", ServerState::Ready, &["search"])], 4, true);

    let view = snapshot.access_view(
        Viewer {
            owner_id: "session",
            parent_id: "",
            features_visible: false,
        },
        &NothingRevoked,
    );

    assert_eq!(view.runtime_generation, 4);
    assert_eq!(view.servers.len(), 1);
    assert_eq!(view.tools.len(), 1);
}

#[test]
fn a_server_offering_only_features_is_named_with_no_tools_under_it() {
    let mut servers = vec![server("docs", ServerState::Ready, &[])];
    servers[0].connection.capabilities = ServerCapabilities {
        prompts: true,
        ..ServerCapabilities::default()
    };
    let snapshot = CatalogSnapshot::of_servers(&servers, 4, false);

    let view = snapshot.access_view(
        Viewer {
            owner_id: "session",
            parent_id: "",
            features_visible: true,
        },
        &NothingRevoked,
    );

    assert_eq!(view.servers.len(), 1);
    assert!(view.tools.is_empty());
}

#[test]
fn a_published_name_answers_with_the_server_and_tool_behind_it() {
    let mut docs = server("docs", ServerState::Failed, &["search"]);
    docs.connection.tool_catalog.tools[0].title = Some("Search docs".to_owned());
    let snapshot = CatalogSnapshot::of_servers(&[docs], 4, true);

    let (server, tool) = snapshot
        .published_tool("mcp__docs__search")
        .expect("a callable server's published tool");
    assert_eq!(server.identity.name, "docs");
    assert_eq!(tool.original_name, "search");
    assert_eq!(tool.title.as_deref(), Some("Search docs"));
    assert!(snapshot.published_tool("search").is_none());
}

#[test]
fn a_server_and_its_own_tool_name_find_the_published_name() {
    let snapshot = CatalogSnapshot::of_servers(
        &[
            server("docs", ServerState::Ready, &["search"]),
            server("wiki", ServerState::Ready, &["search"]),
        ],
        4,
        false,
    );

    assert_eq!(snapshot.published_name("wiki", "search"), Some("mcp__wiki__search"));
    assert_eq!(snapshot.published_name("wiki", "page"), None);
    assert_eq!(snapshot.published_name("blog", "search"), None);
}

#[test]
fn a_server_off_the_roster_or_not_callable_names_no_tool() {
    let mut retiring = server("docs", ServerState::Ready, &["search"]);
    retiring.mark_retiring();
    let snapshot = CatalogSnapshot::of_servers(
        &[retiring, server("wiki", ServerState::Disconnected, &["page"])],
        4,
        false,
    );

    assert!(snapshot.published_tool("mcp__docs__search").is_none());
    assert!(snapshot.published_tool("mcp__wiki__page").is_none());
}

#[test]
fn a_tool_repeats_safely_only_when_it_says_it_reads_or_is_idempotent() {
    let tool = |annotations: Option<&str>| SnapshotTool {
        name: "mcp__s__t".to_owned(),
        original_name: "t".to_owned(),
        title: None,
        annotations_json: annotations.map(str::to_owned),
    };
    assert!(!tool(None).repeats_safely());
    assert!(!tool(Some("{}")).repeats_safely());
    assert!(!tool(Some(r#"{"destructiveHint":false,"idempotentHint":false}"#)).repeats_safely());
    assert!(!tool(Some("not json")).repeats_safely());
    assert!(tool(Some(r#"{"idempotentHint":true}"#)).repeats_safely());
    assert!(tool(Some(r#"{"readOnlyHint":true,"title":"Look"}"#)).repeats_safely());
}
