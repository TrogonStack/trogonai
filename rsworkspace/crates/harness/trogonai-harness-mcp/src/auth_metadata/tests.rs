use super::*;

fn scopes(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| String::from(*value)).collect()
}

#[test]
fn a_server_reached_at_a_path_is_asked_under_that_path_first() {
    assert_eq!(
        protected_resource_metadata_urls("https://mcp.example/a/b").expect("a discoverable resource"),
        vec![
            String::from("https://mcp.example/.well-known/oauth-protected-resource/a/b"),
            String::from("https://mcp.example/.well-known/oauth-protected-resource"),
        ]
    );
}

#[test]
fn a_server_at_the_root_is_asked_once() {
    assert_eq!(
        protected_resource_metadata_urls("https://mcp.example/").expect("a resource"),
        vec![String::from("https://mcp.example/.well-known/oauth-protected-resource")]
    );
    assert_eq!(
        protected_resource_metadata_urls("https://mcp.example").expect("a resource"),
        vec![String::from("https://mcp.example/.well-known/oauth-protected-resource")]
    );
}

#[test]
fn what_is_not_a_resource_url_is_not_discovered_for() {
    assert_eq!(
        protected_resource_metadata_urls("not a url"),
        Err(MetadataError::InvalidEndpoint)
    );
}

#[test]
fn an_issuer_at_the_root_is_asked_at_both_well_known_spellings() {
    assert_eq!(
        authorization_metadata_urls("https://issuer.example").expect("an issuer"),
        vec![
            String::from("https://issuer.example/.well-known/oauth-authorization-server"),
            String::from("https://issuer.example/.well-known/openid-configuration"),
        ]
    );
}

#[test]
fn an_issuer_with_a_path_is_also_asked_where_older_deployments_answer() {
    assert_eq!(
        authorization_metadata_urls("https://issuer.example/tenant").expect("an issuer"),
        vec![
            String::from("https://issuer.example/.well-known/oauth-authorization-server/tenant"),
            String::from("https://issuer.example/.well-known/openid-configuration/tenant"),
            String::from("https://issuer.example/tenant/.well-known/openid-configuration"),
        ]
    );
}

#[test]
fn an_issuer_that_is_an_address_but_not_an_identity_is_refused() {
    for issuer in [
        "http://issuer.example",
        "https://issuer.example?tenant=a",
        "https://issuer.example#a",
        "not a url",
    ] {
        assert_eq!(
            authorization_metadata_urls(issuer),
            Err(MetadataError::InvalidIssuer),
            "{issuer}"
        );
    }
}

#[test]
fn an_issuer_on_loopback_is_an_identity_a_client_will_trust() {
    assert_eq!(
        authorization_metadata_urls("http://127.0.0.1:9000").expect("a loopback issuer"),
        vec![
            String::from("http://127.0.0.1:9000/.well-known/oauth-authorization-server"),
            String::from("http://127.0.0.1:9000/.well-known/openid-configuration"),
        ]
    );
}

#[test]
fn a_resource_document_says_who_speaks_for_the_server() {
    let metadata = parse_resource_metadata(
            br#"{"resource":"https://mcp.example/","authorization_servers":["https://issuer.example"],"scopes_supported":["read","write"]}"#,
            "https://mcp.example/a",
        )
        .expect("a resource document");
    assert_eq!(metadata.resource, "https://mcp.example/");
    assert_eq!(metadata.authorization_servers, scopes(&["https://issuer.example"]));
    assert_eq!(metadata.scopes_supported, scopes(&["read", "write"]));
}

#[test]
fn a_resource_that_does_not_cover_the_server_hands_authority_to_nobody() {
    assert_eq!(
        parse_resource_metadata(
            br#"{"resource":"https://elsewhere.example/","authorization_servers":["https://issuer.example"]}"#,
            "https://mcp.example/a",
        ),
        Err(MetadataError::ResourceMismatch)
    );
}

#[test]
fn a_resource_covers_a_longer_endpoint_only_at_a_path_boundary() {
    assert!(resource_covers_endpoint(
        "https://mcp.example/a",
        "https://mcp.example/a"
    ));
    assert!(resource_covers_endpoint(
        "https://mcp.example/a",
        "https://mcp.example/a/b"
    ));
    assert!(resource_covers_endpoint(
        "https://mcp.example/",
        "https://mcp.example/a"
    ));
    assert!(!resource_covers_endpoint(
        "https://mcp.example/a",
        "https://mcp.example/ab"
    ));
    assert!(!resource_covers_endpoint(
        "https://mcp.example/b",
        "https://mcp.example/a"
    ));
}

#[test]
fn a_resource_document_that_names_nobody_is_refused() {
    assert_eq!(
        parse_resource_metadata(
            br#"{"resource":"https://mcp.example/","authorization_servers":[]}"#,
            "https://mcp.example/",
        ),
        Err(MetadataError::InvalidField)
    );
    assert_eq!(
        parse_resource_metadata(br#"{"resource":"https://mcp.example/"}"#, "https://mcp.example/"),
        Err(MetadataError::MissingField)
    );
    assert_eq!(
        parse_resource_metadata(b"[]", "https://mcp.example/"),
        Err(MetadataError::NotAnObject)
    );
    assert_eq!(
        parse_resource_metadata(b"{", "https://mcp.example/"),
        Err(MetadataError::NotAnObject)
    );
}

fn authorization_document() -> &'static [u8] {
    br#"{"issuer":"https://issuer.example","authorization_endpoint":"https://issuer.example/authorize","token_endpoint":"https://issuer.example/token","registration_endpoint":"https://issuer.example/register","revocation_endpoint":null,"scopes_supported":["read"],"grant_types_supported":["authorization_code","refresh_token"],"code_challenge_methods_supported":["S256"],"authorization_response_iss_parameter_supported":true}"#
}

#[test]
fn an_authorization_document_says_where_to_send_a_person_and_where_to_exchange_a_code() {
    let AuthorizationMetadataOutcome::Metadata(metadata) =
        parse_authorization_metadata(authorization_document(), "https://issuer.example")
            .expect("an authorization document")
    else {
        panic!("expected the issuer that was asked for")
    };
    assert_eq!(
        metadata.authorization_endpoint.as_deref(),
        Some("https://issuer.example/authorize")
    );
    assert_eq!(metadata.token_endpoint, "https://issuer.example/token");
    assert_eq!(
        metadata.registration_endpoint.as_deref(),
        Some("https://issuer.example/register")
    );
    assert_eq!(metadata.revocation_endpoint, None);
    assert!(metadata.authorization_response_iss_parameter_supported);
    assert!(!metadata.client_id_metadata_document_supported);
}

#[test]
fn a_server_that_says_nothing_about_client_authentication_is_read_as_saying_the_default() {
    let AuthorizationMetadataOutcome::Metadata(metadata) =
        parse_authorization_metadata(authorization_document(), "https://issuer.example")
            .expect("an authorization document")
    else {
        panic!("expected the issuer that was asked for")
    };
    assert_eq!(
        metadata.token_endpoint_auth_methods_supported,
        scopes(&["client_secret_basic"])
    );
    assert!(metadata.supports(Capability::ClientSecretBasic));
    assert!(!metadata.supports(Capability::ClientSecretPost));
    assert!(!metadata.supports(Capability::NoClientAuthentication));
    assert!(metadata.supports(Capability::S256));
    assert!(metadata.supports(Capability::RefreshToken));
}

#[test]
fn a_server_answering_under_another_name_is_shown_rather_than_refused() {
    assert_eq!(
        parse_authorization_metadata(authorization_document(), "https://elsewhere.example")
            .expect("a readable document"),
        AuthorizationMetadataOutcome::IssuerMismatch(IssuerMismatch::new(
            IssuerMismatchSource::AuthorizationMetadata,
            "https://elsewhere.example",
            "https://issuer.example"
        ))
    );
}

#[test]
fn an_endpoint_a_credential_may_not_be_sent_to_is_refused() {
    assert_eq!(
            parse_authorization_metadata(
                br#"{"issuer":"https://issuer.example","authorization_endpoint":"http://issuer.example/authorize","token_endpoint":"https://issuer.example/token"}"#,
                "https://issuer.example",
            ),
            Err(MetadataError::InvalidUrl)
        );
    assert_eq!(
            parse_authorization_metadata(
                br#"{"issuer":"https://issuer.example","authorization_endpoint":"https://issuer.example/authorize#a","token_endpoint":"https://issuer.example/token"}"#,
                "https://issuer.example",
            ),
            Err(MetadataError::InvalidUrl)
        );
}

/// RFC 8414 requires `authorization_endpoint` only when a grant type uses it; a
/// server that takes machine grants alone (a workload authorization grant)
/// publishes none, and its metadata is still metadata.
#[test]
fn a_server_without_a_browser_flow_publishes_no_authorization_endpoint() {
    let Ok(AuthorizationMetadataOutcome::Metadata(metadata)) = parse_authorization_metadata(
        br#"{"issuer":"https://issuer.example","token_endpoint":"https://issuer.example/token"}"#,
        "https://issuer.example",
    ) else {
        panic!("metadata without an authorization endpoint parses");
    };
    assert_eq!(metadata.authorization_endpoint, None);
    assert_eq!(
        parse_authorization_metadata(br#"{"issuer":"https://issuer.example"}"#, "https://issuer.example"),
        Err(MetadataError::MissingField),
        "the token endpoint is still required"
    );
}

#[test]
fn what_the_server_asked_for_wins_over_what_the_person_configured() {
    assert_eq!(
        requested_scope(
            &scopes(&["configured"]),
            Some("asked"),
            &scopes(&["advertised"]),
            None,
            false,
        )
        .expect("a scope"),
        Some(String::from("asked"))
    );
}

#[test]
fn what_the_person_configured_wins_over_what_the_server_advertises() {
    assert_eq!(
        requested_scope(
            &scopes(&["configured", "also"]),
            None,
            &scopes(&["advertised"]),
            None,
            false,
        )
        .expect("a scope"),
        Some(String::from("configured also"))
    );
    assert_eq!(
        requested_scope(&[], None, &scopes(&["advertised"]), None, false).expect("a scope"),
        Some(String::from("advertised"))
    );
}

#[test]
fn what_was_already_granted_is_never_dropped_by_asking_for_more() {
    assert_eq!(
        requested_scope(&[], Some("write"), &[], Some("read"), false).expect("a scope"),
        Some(String::from("read write"))
    );
}

#[test]
fn a_scope_asked_for_twice_is_asked_for_once() {
    assert_eq!(
        requested_scope(&[], Some("read read write"), &[], Some("read"), true).expect("a scope"),
        Some(String::from("read write offline_access"))
    );
}

#[test]
fn asking_for_nothing_asks_for_nothing() {
    assert_eq!(requested_scope(&[], None, &[], None, false).expect("no scope"), None);
    assert_eq!(
        requested_scope(&[], Some("  \t\r\n "), &[], None, false).expect("no scope"),
        None
    );
}

#[test]
fn a_scope_that_could_not_survive_the_wire_is_refused() {
    assert_eq!(
        requested_scope(&[], Some("re\"ad"), &[], None, false),
        Err(ScopeError::InvalidToken)
    );
    assert_eq!(
        requested_scope(&[], Some("re\\ad"), &[], None, false),
        Err(ScopeError::InvalidToken)
    );
    assert_eq!(
        requested_scope(&[], Some(&"a".repeat(257)), &[], None, false),
        Err(ScopeError::InvalidToken)
    );
    assert_eq!(
        requested_scope(&[], Some(&"a".repeat(256)), &[], None, false).expect("a scope"),
        Some("a".repeat(256))
    );
}

#[test]
fn more_scopes_than_one_request_may_carry_is_refused() {
    let many: Vec<String> = (0..64).map(|index| format!("scope{index}")).collect();
    assert!(requested_scope(&many, None, &[], None, false).is_ok());
    assert_eq!(
        requested_scope(&many, None, &[], None, true),
        Err(ScopeError::TooManyTokens)
    );
}
