use super::*;
use crate::contract::{AuthConfig, ServerConfig};
use crate::runtime::Access;

fn guard() -> OperationAccessGuard<'static> {
    futures_executor::block_on(OperationAccessGuard::new(Access::Unrestricted, 1))
        .expect("an unrestricted caller passes")
}

fn failed(name: &str) -> McpServer {
    let mut server = McpServer::configured(ServerConfig {
        name: name.to_owned(),
        ..ServerConfig::default()
    });
    server.state = ServerState::Failed;
    server
}

#[test]
fn a_server_that_would_take_a_sign_in_says_who_has_to_do_it() {
    let mut server = failed("docs");
    server.config.auth = Some(AuthConfig::default());
    let rendered = render_authentication_required(&[server], &guard(), "docs").expect("the server needs a sign in");
    assert!(rendered.contains(r#""server":"docs""#));
    assert!(rendered.contains(r#""interactive":true"#));
    assert!(rendered.contains("/mcp auth"));
}

#[test]
fn a_server_waiting_on_a_token_names_the_variable_to_set() {
    let mut server = failed("docs");
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    let rendered = render_authentication_required(&[server], &guard(), "docs").expect("the server needs a token");
    assert!(rendered.contains(r#""interactive":false"#));
    assert!(rendered.contains(r#""environment":"DOCS_TOKEN""#));
}

#[test]
fn a_server_that_refused_without_being_configured_for_auth_still_asks_for_a_sign_in() {
    let mut server = failed("docs");
    server.pending_auth_challenge = Some(crate::auth_challenge::Challenge::default());
    let rendered =
        render_authentication_required(&[server], &guard(), "docs").expect("the server asked for credentials");
    assert!(rendered.contains(r#""interactive":true"#));
}

#[test]
fn a_server_that_failed_for_some_other_reason_is_not_reported_as_needing_credentials() {
    assert!(render_authentication_required(&[failed("docs")], &guard(), "docs").is_none());
}

#[test]
fn a_server_that_is_answering_is_never_reported() {
    let mut server = failed("docs");
    server.config.auth = Some(AuthConfig::default());
    server.state = ServerState::Ready;
    assert!(render_authentication_required(&[server], &guard(), "docs").is_none());
}

#[test]
fn the_first_server_needing_credentials_is_the_one_named() {
    let mut first = failed("alpha");
    first.config.bearer_token_env = Some("ALPHA_TOKEN".to_owned());
    let mut second = failed("beta");
    second.config.auth = Some(AuthConfig::default());
    let rendered =
        render_authentication_required(&[first, second], &guard(), "alpha").expect("a server needs credentials");
    assert!(rendered.contains(r#""server":"alpha""#));
}

#[test]
fn a_server_name_carrying_markup_reaches_the_model_encoded() {
    let mut server = failed("<docs>");
    server.config.auth = Some(AuthConfig::default());
    let rendered = render_authentication_required(&[server], &guard(), "<docs>").expect("the server needs a sign in");
    assert!(rendered.contains(r#""server":"&lt;docs&gt;""#));
}

#[test]
fn a_failed_server_is_not_named_when_the_query_does_not_name_it() {
    let mut server = failed("docs");
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    assert!(render_authentication_required(&[server], &guard(), "find").is_none());
}

#[test]
fn a_query_that_names_a_failed_server_as_a_whole_token_is_answered() {
    let mut server = failed("docs");
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    let rendered = render_authentication_required(&[server], &guard(), "call docs please")
        .expect("the query named the server that needs credentials");
    assert!(rendered.contains("DOCS_TOKEN"));
}

#[test]
fn a_query_that_only_partially_matches_a_server_name_is_not_enough() {
    let mut server = failed("docs");
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    assert!(render_authentication_required(&[server], &guard(), "doc").is_none());
}

#[test]
fn a_server_asking_for_credentials_is_named_whatever_its_connection_did() {
    for state in [ServerState::Ready, ServerState::Disconnected, ServerState::Failed] {
        let mut server = failed("docs");
        server.state = state;
        server.pending_auth_challenge = Some(crate::auth_challenge::Challenge::default());
        let rendered =
            render_authentication_required(&[server], &guard(), "docs").expect("the server asked for credentials");
        assert!(rendered.contains("Run /mcp auth docs --open"), "{rendered}");
    }
}

#[test]
fn a_token_variable_is_only_blamed_once_the_server_failed() {
    let mut server = failed("docs");
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    server.state = ServerState::Disconnected;
    assert!(render_authentication_required(&[server], &guard(), "docs").is_none());
}

#[test]
fn a_server_that_refused_a_workload_grant_does_not_send_anyone_to_sign_in() {
    let mut server = failed("incidents");
    server.config.auth = Some(AuthConfig {
        workload_grant_command: vec!["wag_mint".to_owned()],
        ..AuthConfig::default()
    });
    let rendered = render_authentication_required(&[server], &guard(), "incidents").expect("the refusal is reported");
    assert!(rendered.contains(r#""interactive":false"#), "{rendered}");
    assert!(rendered.contains("workload authorization grant"), "{rendered}");
    assert!(!rendered.contains("/mcp auth"), "{rendered}");
}
