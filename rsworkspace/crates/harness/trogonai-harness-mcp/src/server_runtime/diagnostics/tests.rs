use super::*;
use crate::health::ConnectionState;
use crate::server_runtime::catalog::McpServerConfig;

fn server(name: &str, command: Option<&str>) -> McpServer {
    McpServer::configured(McpServerConfig {
        name: name.to_owned(),
        command: command.map(str::to_owned),
        ..McpServerConfig::default()
    })
}

fn snapshot(name: &str, required: bool, connection: ConnectionState) -> ServerSnapshot {
    ServerSnapshot {
        configured_name: name.to_owned(),
        required,
        connection,
        ..ServerSnapshot::default()
    }
}

#[test]
fn every_configured_server_is_described() {
    let servers = vec![server("docs", Some("docs-server")), server("web", None)];
    let described = server_diagnostics(&servers, false).expect("nothing is discovering");
    assert_eq!(described.len(), 2);
    assert_eq!(described[0].name, "docs");
    assert_eq!(described[0].command, "docs-server");
    assert_eq!(described[1].command, "");
    assert_eq!(described[0].state, ServerState::Disconnected);
}

#[test]
fn a_listing_taken_while_discovery_runs_would_not_stay_true() {
    let servers = vec![server("docs", None)];
    assert_eq!(server_diagnostics(&servers, true).err(), Some(DiscoveryInProgressError));
}

#[test]
fn a_server_whose_catalog_is_out_of_reach_offers_nothing() {
    let mut server = server("docs", None);
    server.state = ServerState::Failed;
    server.connection.tool_catalog.available = false;
    let described = server_diagnostics(std::slice::from_ref(&server), false).expect("nothing is discovering");
    assert_eq!(described[0].tool_count, 0);
}

#[test]
fn a_failure_a_server_explained_is_repeated_as_it_explained_it() {
    let mut server = server("docs", None);
    server.fail("the program is not installed");
    let described = server_diagnostics(std::slice::from_ref(&server), false).expect("nothing is discovering");
    assert_eq!(described[0].last_error.as_deref(), Some("the program is not installed"));
}

#[test]
fn a_server_that_has_become_ready_no_longer_shows_its_old_failure() {
    let mut server = server("docs", None);
    server.fail("the program is not installed");
    server.ready(0);
    let described = server_diagnostics(std::slice::from_ref(&server), false).expect("nothing is discovering");
    assert_eq!(
        described[0].last_error, None,
        "a server that has since connected is not still explaining a stale failure"
    );
}

#[test]
fn a_startup_nothing_blocks_names_nothing() {
    let servers = vec![snapshot("docs", true, ConnectionState::Ready)];
    assert_eq!(required_startup_failure(&servers), None);
}

#[test]
fn a_blocked_startup_names_the_server_that_blocked_it() {
    let mut down = snapshot("docs", true, ConnectionState::Failed);
    down.failure = Some("the program is not installed".to_owned());
    let servers = vec![snapshot("web", false, ConnectionState::Ready), down];
    assert_eq!(
        required_startup_failure(&servers).as_deref(),
        Some("Required MCP server 'docs' is failed: the program is not installed")
    );
}

#[test]
fn a_server_that_said_nothing_about_why_is_answered_for() {
    let servers = vec![snapshot("docs", true, ConnectionState::Failed)];
    let message = required_startup_failure(&servers).expect("a blocked startup");
    assert!(message.ends_with(UNEXPLAINED));
}

#[test]
fn only_the_first_required_server_that_is_down_is_named() {
    let mut first = snapshot("docs", true, ConnectionState::Failed);
    first.failure = Some("first".to_owned());
    let mut second = snapshot("web", true, ConnectionState::Failed);
    second.failure = Some("second".to_owned());
    let servers = vec![first, second];
    let message = required_startup_failure(&servers).expect("a blocked startup");
    assert!(message.contains("first"));
    assert!(!message.contains("second"));
}

#[test]
fn a_ready_required_server_asking_for_credentials_blocks_and_says_so() {
    let mut challenged = snapshot("docs", true, ConnectionState::Ready);
    challenged.authentication = crate::health::AuthenticationState::Required;
    let message = required_startup_failure(&[challenged]).expect("a blocked startup");
    assert!(message.starts_with("Required MCP server 'docs' is needs_auth:"));
}

#[test]
fn a_listed_server_reports_the_status_every_surface_reports() {
    let mut challenged = server("docs", None);
    challenged.state = ServerState::Failed;
    challenged.pending_auth_challenge = Some(crate::auth_challenge::Challenge::default());
    let described = server_diagnostics(&[challenged, server("web", None)], false).expect("nothing is discovering");
    assert_eq!(described[0].status, ServerStatus::NeedsAuth);
    assert_eq!(described[1].status, ServerStatus::Unavailable);
}
