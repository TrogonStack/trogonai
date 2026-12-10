use trogonai_harness_host::MapEnvironment;
use trogonai_harness_types::Credential;

use super::*;
use crate::contract::{HttpHeaderEnv, ServerConfig};
use crate::credentials::Credentials;

fn server() -> McpServer {
    McpServer::configured(ServerConfig {
        name: "docs".to_owned(),
        ..ServerConfig::default()
    })
}

fn credentials(token: &str) -> Credentials {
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
        expires_at_ms: 100_000,
        authorization_endpoint: Some("https://issuer.test/authorize".to_owned()),
        token_endpoint: "https://issuer.test/token".to_owned(),
        revocation_endpoint: None,
    }
}

#[test]
fn a_server_over_a_pipe_has_one_identity_whatever_the_environment_says() {
    let mut server = server();
    server.config.transport = McpTransport::Stdio;
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    let bare = current_auth_identity(&server, &MapEnvironment::new()).expect("a pipe reads no headers");
    let bound = current_auth_identity(&server, &MapEnvironment::new().with("DOCS_TOKEN", "t"))
        .expect("a pipe reads no headers");
    assert_eq!(bare, bound);
    assert_eq!(bare, auth_identity_for_headers(&[]));
}

#[test]
fn a_remote_server_reached_with_a_different_token_is_a_different_caller() {
    let mut server = server();
    server.config.transport = McpTransport::Http;
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    let first =
        current_auth_identity(&server, &MapEnvironment::new().with("DOCS_TOKEN", "one")).expect("the variable is set");
    let second =
        current_auth_identity(&server, &MapEnvironment::new().with("DOCS_TOKEN", "two")).expect("the variable is set");
    assert_ne!(first, second);
}

#[test]
fn a_remote_server_being_logged_out_of_has_no_identity_to_cache_under() {
    let mut server = server();
    server.config.transport = McpTransport::Http;
    server.auth_logout_in_progress = true;
    assert_eq!(
        current_auth_identity(&server, &MapEnvironment::new()).err(),
        Some(HeaderResolutionError::AuthorityChanged),
    );
}

#[test]
fn a_server_with_nothing_configured_is_reached_with_nothing() {
    let resolved = build_resolved_headers(&server(), &MapEnvironment::new()).expect("nothing to work out");
    assert!(resolved.headers.is_empty());
    assert!(resolved.authorization.is_none());
}

#[test]
fn a_header_reading_from_the_environment_carries_what_is_bound_now() {
    let mut server = server();
    server.config.header_env = vec![HttpHeaderEnv {
        name: "X-Tenant".to_owned(),
        env: "DOCS_TENANT".to_owned(),
    }];
    let environment = MapEnvironment::new().with("DOCS_TENANT", "acme");
    let resolved = build_resolved_headers(&server, &environment).expect("the variable is set");
    assert_eq!(resolved.headers[0].name, "X-Tenant");
    assert_eq!(resolved.headers[0].value, "acme");
}

#[test]
fn a_header_whose_variable_is_unset_names_the_variable_rather_than_being_left_out() {
    let mut server = server();
    server.config.header_env = vec![HttpHeaderEnv {
        name: "X-Tenant".to_owned(),
        env: "DOCS_TENANT".to_owned(),
    }];
    assert_eq!(
        build_resolved_headers(&server, &MapEnvironment::new()).err(),
        Some(HeaderResolutionError::HeaderEnvironmentMissing(
            "DOCS_TENANT".to_owned()
        )),
    );
}

#[test]
fn a_header_value_with_a_line_break_names_its_variable_and_never_its_value() {
    let mut server = server();
    server.config.header_env = vec![HttpHeaderEnv {
        name: "X-Tenant".to_owned(),
        env: "DOCS_TENANT".to_owned(),
    }];
    let environment = MapEnvironment::new().with("DOCS_TENANT", "acme\r\nX-Injected: 1");
    let refusal = build_resolved_headers(&server, &environment).expect_err("a line break");
    assert_eq!(
        refusal,
        HeaderResolutionError::HeaderEnvironmentInvalid("DOCS_TENANT".to_owned())
    );
    let said = format!("{refusal:?}");
    assert!(said.contains("DOCS_TENANT"), "{said}");
    assert!(!said.contains("acme"), "{said}");
}

#[test]
fn a_bearer_token_with_a_line_break_names_its_variable_and_never_its_value() {
    let mut server = server();
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    let environment = MapEnvironment::new().with("DOCS_TOKEN", "s3cr\net");
    let refusal = build_resolved_headers(&server, &environment).expect_err("a line break");
    assert_eq!(
        refusal,
        HeaderResolutionError::BearerEnvironmentInvalid("DOCS_TOKEN".to_owned())
    );
    let rendered = format!("{refusal}");
    assert!(!rendered.contains("s3cr"));
}

#[test]
fn credentials_in_hand_outrank_a_token_read_from_the_environment() {
    let mut server = server();
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    server.auth_credentials = Some(credentials("obtained"));
    let environment = MapEnvironment::new().with("DOCS_TOKEN", "configured");
    let resolved = build_resolved_headers(&server, &environment).expect("credentials are held");
    assert_eq!(
        resolved
            .authorization
            .as_ref()
            .expect("an authorization header")
            .expose_text(),
        "Bearer obtained",
    );
    assert_eq!(resolved.headers[0].name, "Authorization");
}

#[test]
fn a_bearer_token_variable_that_is_unset_is_refused_rather_than_sent_empty() {
    let mut server = server();
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    assert_eq!(
        build_resolved_headers(&server, &MapEnvironment::new()).err(),
        Some(HeaderResolutionError::BearerEnvironmentMissing("DOCS_TOKEN".to_owned())),
    );
}

#[test]
fn a_server_giving_up_its_credentials_presents_nothing_at_all() {
    let mut server = server();
    server.auth_credentials = Some(credentials("obtained"));
    server.auth_logout_in_progress = true;
    assert_eq!(
        build_resolved_headers(&server, &MapEnvironment::new()).err(),
        Some(HeaderResolutionError::AuthorityChanged),
    );
}

#[test]
fn a_configured_header_trogonai_would_not_send_is_refused() {
    let mut server = server();
    server.config.headers = vec![HttpHeader {
        name: "Host".to_owned(),
        value: "elsewhere.test".to_owned(),
    }];
    assert!(matches!(
        build_resolved_headers(&server, &MapEnvironment::new()),
        Err(HeaderResolutionError::Invalid(_)),
    ));
}

#[test]
fn a_refresh_that_could_not_be_worked_out_leaves_the_old_headers_alone() {
    let mut server = server();
    server.connection.resolved_headers = vec![HttpHeader {
        name: "X-Tenant".to_owned(),
        value: "acme".to_owned(),
    }];
    server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    assert!(refresh_resolved_headers(&mut server, &MapEnvironment::new()).is_err());
    assert_eq!(server.connection.resolved_headers.len(), 1);
    assert_eq!(server.connection.resolved_headers[0].value, "acme");
}

#[test]
fn a_refresh_that_worked_replaces_what_the_server_was_holding() {
    let mut server = server();
    server.connection.resolved_headers = vec![HttpHeader {
        name: "X-Tenant".to_owned(),
        value: "stale".to_owned(),
    }];
    server.auth_credentials = Some(credentials("obtained"));
    refresh_resolved_headers(&mut server, &MapEnvironment::new()).expect("credentials are held");
    assert_eq!(server.connection.resolved_headers.len(), 1);
    assert_eq!(server.connection.resolved_headers[0].name, "Authorization");
    assert!(server.connection.resolved_authorization.is_some());
}
