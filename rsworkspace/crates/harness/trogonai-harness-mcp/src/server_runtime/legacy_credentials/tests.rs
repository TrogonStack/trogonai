use trogonai_harness_host::MapEnvironment;
use trogonai_harness_types::Credential;

use super::*;
use crate::contract::{HttpHeader, McpTransport, ServerConfig};
use crate::credentials::Credentials;
use crate::server_runtime::resolved_headers::refresh_resolved_headers;

fn server() -> McpServer {
    let mut server = McpServer::configured(ServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        ..ServerConfig::default()
    });
    server.config.transport = McpTransport::Http;
    server
}

fn credentials(token: &str, expires_at_ms: i64) -> Credentials {
    Credentials {
        endpoint: "https://docs.test/mcp".to_owned(),
        resource: "https://docs.test/".to_owned(),
        issuer: "https://issuer.test".to_owned(),
        client_id: Some("client".to_owned()),
        client_secret: None,
        access_token: Credential::new(token).expect("a non-empty token"),
        refresh_token: None,
        scope: "read".to_owned(),
        token_type: "Bearer".to_owned(),
        token_endpoint_auth_method: "none".to_owned(),
        expires_at_ms,
        authorization_endpoint: Some("https://issuer.test/authorize".to_owned()),
        token_endpoint: "https://issuer.test/token".to_owned(),
        revocation_endpoint: None,
    }
}

#[test]
fn a_connection_opened_under_the_headers_it_still_holds_is_reused() {
    let mut server = server();
    server.auth_credentials = Some(credentials("obtained", i64::MAX));
    refresh_resolved_headers(&mut server, &MapEnvironment::new()).expect("credentials are held");
    assert!(
        !legacy_connection_needs_credential_update(&server, &MapEnvironment::new(), 0).expect("the headers resolve")
    );
}

#[test]
fn a_token_that_is_about_to_expire_is_stale_before_anything_is_compared() {
    let mut server = server();
    server.auth_credentials = Some(credentials("obtained", 1_000));
    refresh_resolved_headers(&mut server, &MapEnvironment::new()).expect("credentials are held");
    assert!(
        legacy_connection_needs_credential_update(&server, &MapEnvironment::new(), 1_000).expect("the headers resolve")
    );
}

#[test]
fn a_token_refreshed_underneath_the_connection_forces_it_open_again() {
    let mut server = server();
    server.auth_credentials = Some(credentials("first", i64::MAX));
    refresh_resolved_headers(&mut server, &MapEnvironment::new()).expect("credentials are held");
    server.auth_credentials = Some(credentials("second", i64::MAX));
    assert!(
        legacy_connection_needs_credential_update(&server, &MapEnvironment::new(), 0).expect("the headers resolve")
    );
}

#[test]
fn a_variable_changed_in_the_environment_forces_it_open_again() {
    let mut server = server();
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    let opened = MapEnvironment::new().with("DOCS_TOKEN", "first");
    refresh_resolved_headers(&mut server, &opened).expect("the variable is set");
    let changed = MapEnvironment::new().with("DOCS_TOKEN", "second");
    assert!(legacy_connection_needs_credential_update(&server, &changed, 0).expect("the headers resolve"));
}

#[test]
fn a_connection_holding_headers_nobody_asked_for_is_opened_again() {
    let mut server = server();
    server.connection.resolved_headers = vec![HttpHeader {
        name: "Authorization".to_owned(),
        value: "Bearer leftover".to_owned(),
    }];
    assert!(
        legacy_connection_needs_credential_update(&server, &MapEnvironment::new(), 0).expect("the headers resolve")
    );
}

#[test]
fn a_server_being_logged_out_of_is_never_judged_reusable() {
    let mut server = server();
    server.auth_logout_in_progress = true;
    assert_eq!(
        legacy_connection_needs_credential_update(&server, &MapEnvironment::new(), 0).err(),
        Some(HeaderResolutionError::AuthorityChanged),
    );
}

#[test]
fn each_legacy_wire_names_itself_in_a_trace_line() {
    assert_eq!(LegacyRemoteTransport::Http(Version::V20250618).label(), "http");
    assert_eq!(LegacyRemoteTransport::Sse.label(), "sse");
}
