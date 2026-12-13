use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, Opening, RecordingUrlOpener, ScriptedLoopback, ScriptedReply,
    ScriptedTransport,
};
use trogonai_harness_host::{
    Command, ExitStatus, LaunchOutcome, OutputCompleteness, ParentEnvironment, ProcessError, ProcessOutput,
    ProcessSpawn,
};

use super::*;

const ENDPOINT: &str = "https://mcp.example.com/mcp";
const ISSUER: &str = "https://auth.example.com";
const CALLBACK: &str = "http://localhost:3000/callback";

#[test]
fn the_state_the_client_appended_is_the_one_the_socket_waits_for() {
    assert_eq!(
        authorization_state("https://a.example/authorize?state=theirs&code_challenge=c&state=mine"),
        Some("mine".to_owned())
    );
    assert_eq!(authorization_state("https://a.example/authorize"), None);
}

fn resource_metadata() -> ScriptedReply {
    ScriptedReply::json(
        r#"{"resource":"https://mcp.example.com/mcp",
                "authorization_servers":["https://auth.example.com"],
                "scopes_supported":["read"]}"#,
    )
}

fn server_metadata() -> ScriptedReply {
    ScriptedReply::json(
        r#"{"issuer":"https://auth.example.com",
                "authorization_endpoint":"https://auth.example.com/authorize",
                "token_endpoint":"https://auth.example.com/token",
                "registration_endpoint":"https://auth.example.com/register",
                "revocation_endpoint":"https://auth.example.com/revoke",
                "code_challenge_methods_supported":["S256"],
                "token_endpoint_auth_methods_supported":["none"],
                "grant_types_supported":["authorization_code","refresh_token"]}"#,
    )
}

fn registered() -> ScriptedReply {
    ScriptedReply::new(201)
        .header("content-type", "application/json")
        .body(br#"{"client_id":"client-123"}"#)
}

fn granted() -> ScriptedReply {
    ScriptedReply::new(302).header(
        "location",
        &format!("{CALLBACK}?code=grant-code&state={}", expected_state()),
    )
}

fn issued() -> ScriptedReply {
    ScriptedReply::json(
        r#"{"access_token":"access-1","refresh_token":"refresh-1",
                "token_type":"Bearer","expires_in":3600,"scope":"read"}"#,
    )
}

/// The state 32 bytes of the fixed entropy encode to.
fn expected_state() -> String {
    encode_url_safe_no_pad(&[7_u8; 32])
}

fn authorizer(http: &Arc<ScriptedTransport>) -> Authorizer {
    let clock = FixedClock::new();
    Authorizer::new(
        Arc::clone(http) as Arc<dyn HttpTransport>,
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        Arc::new(FixedEntropy::repeating([7])),
    )
}

fn config() -> ClientConfig {
    ClientConfig::default()
}

fn options<'run>(challenge: &'run Challenge, config: &'run ClientConfig) -> AuthorizationOptions<'run> {
    AuthorizationOptions {
        endpoint: ENDPOINT,
        challenge,
        config,
        previous_scope: None,
    }
}

fn run(http: &Arc<ScriptedTransport>, config: &ClientConfig) -> Result<AuthorizationResult, AuthorizationError> {
    let challenge = Challenge::default();
    let options = options(&challenge, config);
    let cancel = CancelToken::default();
    block_on(authorizer(http).authorize_automated(&options, &cancel))
}

fn full_script() -> Arc<ScriptedTransport> {
    Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(registered())
            .answering(granted())
            .answering(issued()),
    )
}

fn body_text(request: &HttpRequest) -> String {
    String::from_utf8(request.body.as_ref().expect("a form body").to_vec()).expect("a form body is text")
}

fn credentials() -> Credentials {
    Credentials {
        endpoint: ENDPOINT.to_owned(),
        resource: ENDPOINT.to_owned(),
        issuer: ISSUER.to_owned(),
        client_id: Some("client-123".to_owned()),
        client_secret: None,
        access_token: Credential::new("access-1").expect("a token"),
        refresh_token: Some(Credential::new("refresh-1").expect("a token")),
        scope: "read".to_owned(),
        token_type: "Bearer".to_owned(),
        token_endpoint_auth_method: "none".to_owned(),
        expires_at_ms: 3_600_000,
        authorization_endpoint: Some("https://auth.example.com/authorize".to_owned()),
        token_endpoint: "https://auth.example.com/token".to_owned(),
        revocation_endpoint: Some("https://auth.example.com/revoke".to_owned()),
    }
}

#[test]
fn an_automated_run_walks_discovery_registration_and_the_exchange() {
    let http = full_script();
    let result = run(&http, &config()).expect("the exchange");
    let AuthorizationResult::Credentials(issued) = result else {
        panic!("the exchange produced a credential");
    };
    assert_eq!(issued.access_token.expose(), "access-1");
    assert_eq!(issued.refresh_token.as_ref().map(Credential::expose), Some("refresh-1"));
    assert_eq!(issued.issuer, ISSUER);
    assert_eq!(issued.resource, ENDPOINT);
    assert_eq!(issued.client_id.as_deref(), Some("client-123"));
    assert_eq!(issued.scope, "read");
    assert_eq!(issued.token_endpoint_auth_method, "none");
    assert_eq!(issued.expires_at_ms, 3_600_000);
    assert_eq!(
        issued.revocation_endpoint.as_deref(),
        Some("https://auth.example.com/revoke")
    );

    let sent = http.sent();
    let urls: Vec<&str> = sent.iter().map(|request| request.url.as_str()).collect();
    assert_eq!(
        urls[0],
        "https://mcp.example.com/.well-known/oauth-protected-resource/mcp"
    );
    assert_eq!(
        urls[1],
        "https://auth.example.com/.well-known/oauth-authorization-server"
    );
    assert_eq!(urls[2], "https://auth.example.com/register");
    assert!(urls[3].starts_with("https://auth.example.com/authorize?"));
    assert_eq!(urls[4], "https://auth.example.com/token");
}

#[test]
fn the_authorization_url_carries_the_state_and_a_sha256_challenge() {
    let http = full_script();
    run(&http, &config()).expect("the exchange");
    let sent = http.sent();
    let url = &sent[3].url;
    assert!(url.contains(&format!("state={}", expected_state())));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("response_type=code"));
    assert!(url.contains("resource=https%3A%2F%2Fmcp.example.com%2Fmcp"));
    assert!(url.contains("scope=read"));
    assert_eq!(sent[3].redirects, Redirects::Returned);
}

#[test]
fn the_token_request_proves_the_verifier_and_names_the_resource() {
    let http = full_script();
    run(&http, &config()).expect("the exchange");
    let sent = http.sent();
    let body = body_text(&sent[4]);
    let verifier = encode_url_safe_no_pad(&[7_u8; 48]);
    assert!(body.contains("grant_type=authorization_code"));
    assert!(body.contains("code=grant-code"));
    assert!(body.contains(&format!("code_verifier={verifier}")));
    assert!(body.contains("resource=https%3A%2F%2Fmcp.example.com%2Fmcp"));
    assert!(body.contains("client_id=client-123"));
    assert_eq!(
        sent[4].headers.get("content-type").map(String::as_str),
        Some("application/x-www-form-urlencoded")
    );
}

#[test]
fn a_configured_client_never_registers() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(granted())
            .answering(issued()),
    );
    let mut config = config();
    config.client_id = Some("preset".to_owned());
    run(&http, &config).expect("the exchange");
    let sent = http.sent();
    assert_eq!(sent.len(), 4);
    assert!(
        sent.iter()
            .all(|request| request.url != "https://auth.example.com/register")
    );
}

#[test]
fn a_client_secret_travels_in_a_header_rather_than_the_body() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(ScriptedReply::json(
                r#"{"issuer":"https://auth.example.com",
                        "authorization_endpoint":"https://auth.example.com/authorize",
                        "token_endpoint":"https://auth.example.com/token",
                        "code_challenge_methods_supported":["S256"],
                        "token_endpoint_auth_methods_supported":["client_secret_basic"]}"#,
            ))
            .answering(granted())
            .answering(issued()),
    );
    let mut config = config();
    config.client_id = Some("preset".to_owned());
    config.client_secret = Some(Credential::new("hunter2").expect("a secret"));
    run(&http, &config).expect("the exchange");
    let sent = http.sent();
    let body = body_text(&sent[3]);
    assert!(!body.contains("hunter2"));
    assert!(!body.contains("client_secret"));
    let header = sent[3].headers.get("authorization").expect("basic auth");
    assert!(header.starts_with("Basic "));
}

#[test]
fn a_server_without_s256_cannot_be_authorized_against() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(ScriptedReply::json(
                r#"{"issuer":"https://auth.example.com",
                        "authorization_endpoint":"https://auth.example.com/authorize",
                        "token_endpoint":"https://auth.example.com/token",
                        "code_challenge_methods_supported":["plain"],
                        "token_endpoint_auth_methods_supported":["none"]}"#,
            )),
    );
    assert_eq!(
        run(&http, &config()).expect_err("no S256"),
        AuthorizationError::PkceS256Unsupported
    );
}

#[test]
fn an_authorization_server_answering_under_another_name_is_shown_not_refused() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(ScriptedReply::json(
                r#"{"issuer":"https://elsewhere.example.com",
                        "authorization_endpoint":"https://auth.example.com/authorize",
                        "token_endpoint":"https://auth.example.com/token",
                        "code_challenge_methods_supported":["S256"],
                        "token_endpoint_auth_methods_supported":["none"]}"#,
            )),
    );
    let AuthorizationResult::IssuerMismatch(mismatch) = run(&http, &config()).expect("a result") else {
        panic!("a mismatch is a result, not a credential");
    };
    assert_eq!(mismatch.expected, ISSUER);
    assert_eq!(mismatch.returned, "https://elsewhere.example.com");
}

#[test]
fn a_well_known_url_that_answers_badly_moves_on_to_the_next() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(404))
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(registered())
            .answering(granted())
            .answering(issued()),
    );
    run(&http, &config()).expect("the exchange");
    let sent = http.sent();
    assert_eq!(
        sent[0].url,
        "https://mcp.example.com/.well-known/oauth-protected-resource/mcp"
    );
    assert_eq!(
        sent[1].url,
        "https://mcp.example.com/.well-known/oauth-protected-resource"
    );
}

#[test]
fn an_authorization_metadata_url_answering_with_a_page_moves_on_to_the_next() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(
                ScriptedReply::new(200)
                    .header("content-type", "text/html")
                    .body(b"<html>"),
            )
            .answering(server_metadata())
            .answering(registered())
            .answering(granted())
            .answering(issued()),
    );
    run(&http, &config()).expect("the exchange");
    let sent = http.sent();
    assert_eq!(
        sent[1].url,
        "https://auth.example.com/.well-known/oauth-authorization-server"
    );
    assert_eq!(sent[2].url, "https://auth.example.com/.well-known/openid-configuration");
}

#[test]
fn a_challenged_metadata_url_that_answers_badly_is_the_end_of_it() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(404)));
    let challenge = Challenge {
        resource_metadata: Some("https://mcp.example.com/.well-known/oauth-protected-resource".to_owned()),
        ..Challenge::default()
    };
    let config = config();
    let options = options(&challenge, &config);
    let cancel = CancelToken::default();
    let refusal = block_on(authorizer(&http).authorize_automated(&options, &cancel))
        .expect_err("the named document did not answer");
    assert_eq!(refusal, AuthorizationError::ResourceMetadataUnavailable);
    assert_eq!(http.sent().len(), 1);
}

#[test]
fn an_authorization_endpoint_that_does_not_redirect_grants_nothing() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(registered())
            .answering(ScriptedReply::json(r#"{"please":"log in"}"#)),
    );
    assert_eq!(
        run(&http, &config()).expect_err("no redirect"),
        AuthorizationError::RedirectMissing
    );
}

#[test]
fn a_redirect_somewhere_other_than_the_callback_is_refused() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(registered())
            .answering(ScriptedReply::new(302).header("location", "https://phish.example.com/callback?code=c&state=s")),
    );
    assert_eq!(
        run(&http, &config()).expect_err("the wrong callback"),
        AuthorizationError::InvalidCallback
    );
}

#[test]
fn a_grant_carrying_another_requests_state_is_refused() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(registered())
            .answering(
                ScriptedReply::new(302).header("location", &format!("{CALLBACK}?code=grant-code&state=somebody-elses")),
            ),
    );
    assert_eq!(
        run(&http, &config()).expect_err("the wrong state"),
        AuthorizationError::Response(AuthorizationResponseError::StateMismatch)
    );
}

#[test]
fn a_grant_naming_another_issuer_is_shown_not_refused() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(ScriptedReply::json(
                r#"{"issuer":"https://auth.example.com",
                        "authorization_endpoint":"https://auth.example.com/authorize",
                        "token_endpoint":"https://auth.example.com/token",
                        "registration_endpoint":"https://auth.example.com/register",
                        "code_challenge_methods_supported":["S256"],
                        "token_endpoint_auth_methods_supported":["none"],
                        "authorization_response_iss_parameter_supported":true}"#,
            ))
            .answering(registered())
            .answering(ScriptedReply::new(302).header(
                "location",
                &format!(
                    "{CALLBACK}?code=grant-code&state={}&iss=https%3A%2F%2Felsewhere.example.com",
                    expected_state()
                ),
            )),
    );
    let AuthorizationResult::IssuerMismatch(mismatch) = run(&http, &config()).expect("a result") else {
        panic!("a mismatch is a result, not a credential");
    };
    assert_eq!(mismatch.returned, "https://elsewhere.example.com");
}

#[test]
fn a_token_endpoint_that_refuses_ends_the_exchange() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(registered())
            .answering(granted())
            .answering(ScriptedReply::new(400)),
    );
    assert_eq!(
        run(&http, &config()).expect_err("the token endpoint refused"),
        AuthorizationError::TokenExchangeFailed
    );
}

fn exchanging(token_reply: ScriptedReply) -> Result<AuthorizationResult, AuthorizationError> {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(registered())
            .answering(granted())
            .answering(token_reply),
    );
    run(&http, &config())
}

fn exchange_refusal(token_reply: ScriptedReply) -> TokenEndpointRefusal {
    match exchanging(token_reply) {
        Err(AuthorizationError::TokenExchangeRefused(refusal)) => refusal,
        other => panic!("the token endpoint refused in its own words, not {other:?}"),
    }
}

#[test]
fn a_slack_user_token_is_sent_as_a_bearer_token() {
    let AuthorizationResult::Credentials(issued) = exchanging(ScriptedReply::json(
        r#"{"ok":true,"access_token":"xoxp-1","token_type":"user","scope":"search:read"}"#,
    ))
    .expect("the exchange") else {
        panic!("the exchange produced a credential");
    };
    assert_eq!(issued.access_token.expose(), "xoxp-1");
    assert_eq!(issued.bearer_header(), "Bearer xoxp-1");
}

#[test]
fn a_token_that_cannot_be_sent_as_a_bearer_token_is_refused() {
    for kind in ["DPoP", "pop", "MAC", "N_A"] {
        let reply = ScriptedReply::json(&format!(r#"{{"access_token":"access-1","token_type":"{kind}"}}"#));
        assert_eq!(
            exchanging(reply).expect_err("the token is bound to a key"),
            AuthorizationError::InvalidTokenResponse,
            "{kind}"
        );
    }
}

#[test]
fn a_token_endpoint_error_on_a_success_status_names_its_code() {
    let refusal = exchange_refusal(ScriptedReply::json(r#"{"ok":false,"error":"invalid_code"}"#));
    assert_eq!(refusal.code(), "invalid_code");
    assert_eq!(refusal.description(), None);
    assert_eq!(refusal.to_string(), "invalid_code");
}

#[test]
fn a_token_endpoint_refusal_is_said_in_its_own_words() {
    let refusal = exchange_refusal(refusing(
        400,
        r#"{"error":"invalid_grant","error_description":"the code \"x\" expired"}"#,
    ));
    assert_eq!(refusal.code(), "invalid_grant");
    assert_eq!(refusal.description(), Some("the code \"x\" expired"));
    assert_eq!(
        AuthorizationError::TokenExchangeRefused(refusal).to_string(),
        "the token exchange was refused: invalid_grant: the code \"x\" expired"
    );
}

#[test]
fn a_token_endpoint_refusal_without_a_code_is_only_a_refusal() {
    for reply in [
        refusing(400, r#"{"errors":["nope"]}"#),
        ScriptedReply::new(502).body(b"<html>bad gateway</html>"),
    ] {
        assert_eq!(
            exchanging(reply).expect_err("the token endpoint refused"),
            AuthorizationError::TokenExchangeFailed
        );
    }
}

#[test]
fn a_well_known_url_answering_with_a_page_is_the_end_of_it() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(
                ScriptedReply::new(200)
                    .header("content-type", "text/html")
                    .body(b"<html>"),
            )
            .answering(resource_metadata()),
    );
    assert_eq!(
        run(&http, &config()).expect_err("not JSON"),
        AuthorizationError::ContentType
    );
    assert_eq!(http.sent().len(), 1);
}

#[test]
fn a_plain_http_authorization_server_is_refused_for_a_remote_resource() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"resource":"https://mcp.example.com/mcp",
                "authorization_servers":["http://auth.example.com"]}"#,
    )));
    assert_eq!(
        run(&http, &config()).expect_err("cleartext to a remote issuer"),
        AuthorizationError::Insecure
    );
}

fn metadata_naming(authorization: &str, token: &str, extra: &str) -> ScriptedReply {
    ScriptedReply::json(&format!(
        r#"{{"issuer":"https://auth.example.com",
                "authorization_endpoint":"{authorization}",
                "token_endpoint":"{token}",
                "code_challenge_methods_supported":["S256"],
                "token_endpoint_auth_methods_supported":["none"]{extra}}}"#
    ))
}

const INTERNAL_URLS: [&str; 8] = [
    "https://10.0.0.5/t",
    "https://127.0.0.1/t",
    "http://localhost:9/t",
    "https://0.0.0.0:1/t",
    "https://169.254.169.254/t",
    "https://metadata.google.internal/t",
    "https://[::1]/t",
    "https://[fd00::1]/t",
];

fn discovering(metadata: ScriptedReply) -> Result<AuthorizationResult, AuthorizationError> {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(metadata)
            .answering(registered())
            .answering(granted())
            .answering(issued()),
    );
    run(&http, &config())
}

#[test]
fn a_discovered_token_registration_or_revocation_endpoint_on_an_internal_host_is_refused() {
    for url in INTERNAL_URLS {
        for reply in [
            metadata_naming("https://auth.example.com/a", url, ""),
            metadata_naming(
                "https://auth.example.com/a",
                "https://auth.example.com/t",
                &format!(r#","registration_endpoint":"{url}""#),
            ),
            metadata_naming(
                "https://auth.example.com/a",
                "https://auth.example.com/t",
                &format!(r#","revocation_endpoint":"{url}""#),
            ),
        ] {
            let refusal = discovering(reply).expect_err(url);
            let expected = if url.starts_with("http:") {
                AuthorizationError::Insecure
            } else {
                AuthorizationError::InternalEndpoint
            };
            assert_eq!(refusal, expected, "{url}");
        }
    }
}

#[test]
fn the_authorization_endpoint_is_only_opened_by_the_browser_so_it_may_be_internal() {
    let reply = metadata_naming("https://10.0.0.5/a", "https://auth.example.com/t", "");
    assert_ne!(discovering(reply).err(), Some(AuthorizationError::InternalEndpoint));
}

#[test]
fn an_issuer_on_an_internal_host_is_never_asked_for_its_metadata() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"resource":"https://mcp.example.com/mcp",
                "authorization_servers":["https://10.0.0.5"]}"#,
    )));
    assert_eq!(
        run(&http, &config()).expect_err("an internal issuer"),
        AuthorizationError::InternalEndpoint
    );
    assert_eq!(http.sent().len(), 1);
}

#[test]
fn a_loopback_server_may_use_a_loopback_authorization_server_and_no_other_internal_host() {
    let endpoint = "http://127.0.0.1:8000/mcp";
    let prm = |issuer: &str| {
        ScriptedReply::json(&format!(
            r#"{{"resource":"{endpoint}","authorization_servers":["{issuer}"]}}"#
        ))
    };
    let metadata = |token: &str| {
        ScriptedReply::json(&format!(
            r#"{{"issuer":"http://127.0.0.1:9",
                    "authorization_endpoint":"http://127.0.0.1:9/a",
                    "token_endpoint":"{token}",
                    "code_challenge_methods_supported":["S256"],
                    "token_endpoint_auth_methods_supported":["none"]}}"#
        ))
    };
    let authorize = |token: &str| {
        let http = Arc::new(
            ScriptedTransport::new()
                .answering(prm("http://127.0.0.1:9"))
                .answering(metadata(token)),
        );
        let challenge = Challenge::default();
        let config = config();
        let options = AuthorizationOptions {
            endpoint,
            challenge: &challenge,
            config: &config,
            previous_scope: None,
        };
        let cancel = CancelToken::default();
        block_on(authorizer(&http).authorize_automated(&options, &cancel))
    };
    assert_eq!(
        authorize("https://10.0.0.5/t").expect_err("another internal host"),
        AuthorizationError::InternalEndpoint
    );
    assert_ne!(
        authorize("http://127.0.0.1:9/t").err(),
        Some(AuthorizationError::InternalEndpoint)
    );
}

#[test]
fn a_stored_token_endpoint_on_an_internal_host_is_not_refreshed_against() {
    let http = Arc::new(ScriptedTransport::new().answering(issued()));
    let mut held = credentials();
    held.token_endpoint = "https://169.254.169.254/token".to_owned();
    let cancel = CancelToken::default();
    let refusal = block_on(authorizer(&http).refresh(
        &held,
        &RefreshControl {
            budget: Duration::from_secs(5),
            cancel: &cancel,
        },
    ))
    .expect_err("an internal token endpoint");
    assert_eq!(refusal, AuthorizationError::InternalEndpoint);
    assert!(http.sent().is_empty());
}

#[test]
fn a_stored_revocation_endpoint_on_an_internal_host_is_not_revoked_against() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200)));
    let mut held = credentials();
    held.revocation_endpoint = Some("https://10.0.0.5/revoke".to_owned());
    let cancel = CancelToken::default();
    let refusal = block_on(authorizer(&http).revoke(&held, &cancel)).expect_err("an internal revocation endpoint");
    assert_eq!(refusal, AuthorizationError::InternalEndpoint);
    assert!(http.sent().is_empty());
}

#[test]
fn no_oauth_request_follows_a_redirect() {
    let http = full_script();
    run(&http, &config()).expect("the exchange");
    for request in http.sent() {
        assert_eq!(request.redirects, Redirects::Returned, "{}", request.url);
    }

    let http = Arc::new(ScriptedTransport::new().answering(issued()));
    let cancel = CancelToken::default();
    block_on(authorizer(&http).refresh(
        &credentials(),
        &RefreshControl {
            budget: Duration::from_secs(5),
            cancel: &cancel,
        },
    ))
    .expect("the refresh");
    assert_eq!(http.sent()[0].redirects, Redirects::Returned);
}

#[test]
fn a_redirect_from_the_token_endpoint_is_a_failure_not_a_place_to_go() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(registered())
            .answering(granted())
            .answering(ScriptedReply::new(307).header("location", "http://10.0.0.5/steal")),
    );
    assert_eq!(
        run(&http, &config()).expect_err("a redirect"),
        AuthorizationError::TokenExchangeFailed
    );
    assert_eq!(http.sent().len(), 5);
}

#[test]
fn a_token_with_a_control_byte_in_it_is_not_a_credential() {
    for body in [
        r#"{"access_token":"secret\r\nX-Injected: 1","token_type":"Bearer"}"#,
        r#"{"access_token":"secret\u0000","token_type":"Bearer"}"#,
        r#"{"access_token":"secret\u007f","token_type":"Bearer"}"#,
        r#"{"access_token":"secret\u00e9","token_type":"Bearer"}"#,
        r#"{"access_token":"ok","refresh_token":"re\nfresh","token_type":"Bearer"}"#,
    ] {
        assert_eq!(
            exchanging(ScriptedReply::json(body)).expect_err(body),
            AuthorizationError::InvalidResponse,
            "{body}"
        );
    }
}

#[test]
fn a_renewed_token_with_a_control_byte_in_it_replaces_nothing() {
    for body in [
        r#"{"access_token":"secret\r\nX: 1","token_type":"Bearer"}"#,
        r#"{"access_token":"ok","refresh_token":"re\u0001fresh","token_type":"Bearer"}"#,
    ] {
        assert_eq!(
            refusal_for(ScriptedReply::json(body)),
            AuthorizationError::InvalidResponse,
            "{body}"
        );
    }
}

#[test]
fn a_printable_token_is_kept_whole() {
    let AuthorizationResult::Credentials(issued) = exchanging(ScriptedReply::json(
        r#"{"access_token":"a b~!","refresh_token":"r-1","token_type":"Bearer"}"#,
    ))
    .expect("the exchange") else {
        panic!("the exchange produced a credential");
    };
    assert_eq!(issued.access_token.expose(), "a b~!");
}

#[test]
fn a_run_nobody_is_waiting_for_reaches_nothing() {
    let http = full_script();
    let challenge = Challenge::default();
    let config = config();
    let options = options(&challenge, &config);
    let cancel = CancelToken::default();
    cancel.cancel();
    let refusal = block_on(authorizer(&http).authorize_automated(&options, &cancel)).expect_err("the caller gave up");
    assert_eq!(refusal, AuthorizationError::Cancelled);
    assert!(http.sent().is_empty());
}

#[test]
fn a_token_response_without_a_lifetime_never_expires_on_its_own() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(registered())
            .answering(granted())
            .answering(ScriptedReply::json(
                r#"{"access_token":"access-1","token_type":"Bearer"}"#,
            )),
    );
    let AuthorizationResult::Credentials(issued) = run(&http, &config()).expect("the exchange") else {
        panic!("the exchange produced a credential");
    };
    assert_eq!(issued.expires_at_ms, i64::MAX);
    assert!(issued.refresh_token.is_none());
}

#[test]
fn a_refresh_replaces_the_token_and_keeps_everything_else() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"access_token":"access-2","token_type":"Bearer","expires_in":60}"#,
    )));
    let cancel = CancelToken::default();
    let held = credentials();
    let renewed = block_on(authorizer(&http).refresh(
        &held,
        &RefreshControl {
            budget: Duration::from_secs(5),
            cancel: &cancel,
        },
    ))
    .expect("the refresh");
    assert_eq!(renewed.access_token.expose(), "access-2");
    assert_eq!(
        renewed.refresh_token.as_ref().map(Credential::expose),
        Some("refresh-1")
    );
    assert_eq!(renewed.scope, "read");
    assert_eq!(renewed.expires_at_ms, 60_000);

    let sent = http.sent();
    assert_eq!(sent[0].url, "https://auth.example.com/token");
    let body = body_text(&sent[0]);
    assert!(body.contains("grant_type=refresh_token"));
    assert!(body.contains("refresh_token=refresh-1"));
}

#[test]
fn a_rotated_refresh_token_replaces_the_one_that_was_held() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"access_token":"access-2","refresh_token":"refresh-2","scope":"read write"}"#,
    )));
    let cancel = CancelToken::default();
    let renewed = block_on(authorizer(&http).refresh(
        &credentials(),
        &RefreshControl {
            budget: Duration::from_secs(5),
            cancel: &cancel,
        },
    ))
    .expect("the refresh");
    assert_eq!(
        renewed.refresh_token.as_ref().map(Credential::expose),
        Some("refresh-2")
    );
    assert_eq!(renewed.scope, "read write");
}

#[test]
fn a_refresh_keeps_a_slack_user_token() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"ok":true,"access_token":"xoxp-2","token_type":"user"}"#,
    )));
    let cancel = CancelToken::default();
    let renewed = block_on(authorizer(&http).refresh(
        &credentials(),
        &RefreshControl {
            budget: Duration::from_secs(5),
            cancel: &cancel,
        },
    ))
    .expect("the refresh");
    assert_eq!(renewed.bearer_header(), "Bearer xoxp-2");
    assert_eq!(renewed.token_type, "user");
}

#[test]
fn a_refresh_to_a_token_bound_to_a_key_is_refused() {
    assert_eq!(
        refusal_for(ScriptedReply::json(
            r#"{"access_token":"access-2","token_type":"dpop"}"#,
        )),
        AuthorizationError::InvalidTokenResponse
    );
}

#[test]
fn a_credential_without_a_refresh_token_cannot_be_renewed() {
    let http = Arc::new(ScriptedTransport::new());
    let cancel = CancelToken::default();
    let mut held = credentials();
    held.refresh_token = None;
    let refusal = block_on(authorizer(&http).refresh(
        &held,
        &RefreshControl {
            budget: Duration::from_secs(5),
            cancel: &cancel,
        },
    ))
    .expect_err("nothing to renew with");
    assert_eq!(refusal, AuthorizationError::RefreshTokenMissing);
    assert!(http.sent().is_empty());
}

fn refusal_for(reply: ScriptedReply) -> AuthorizationError {
    let http = Arc::new(ScriptedTransport::new().answering(reply));
    let cancel = CancelToken::default();
    block_on(authorizer(&http).refresh(
        &credentials(),
        &RefreshControl {
            budget: Duration::from_secs(5),
            cancel: &cancel,
        },
    ))
    .expect_err("the issuer refused")
}

fn refusing(status: u16, body: &str) -> ScriptedReply {
    ScriptedReply::new(status)
        .header("content-type", "application/json")
        .body(body.as_bytes())
}

#[test]
fn an_issuer_that_will_never_renew_declares_the_renewal_dead() {
    for reply in [
        refusing(400, r#"{"error":"invalid_grant"}"#),
        refusing(401, r#"{"error":"invalid_client"}"#),
        refusing(400, r#"{"error":"unauthorized_client"}"#),
        refusing(200, r#"{"ok":false,"error":"invalid_refresh_token"}"#),
        refusing(200, r#"{"ok":false,"error":"invalid_grant"}"#),
    ] {
        assert_eq!(refusal_for(reply), AuthorizationError::RefreshRejected);
    }
}

#[test]
fn a_success_status_naming_a_passing_error_is_not_a_dead_renewal() {
    for reply in [
        refusing(200, r#"{"ok":false,"error":"internal_error"}"#),
        refusing(200, r#"{"ok":false}"#),
    ] {
        assert_eq!(refusal_for(reply), AuthorizationError::RefreshUnavailable);
    }
}

#[test]
fn a_refusal_that_does_not_kill_the_grant_can_be_retried() {
    for reply in [
        ScriptedReply::new(400),
        refusing(400, r#"{"error":"temporarily_unavailable"}"#),
        refusing(400, "{}"),
        refusing(429, r#"{"error":"invalid_grant"}"#),
        refusing(503, r#"{"error":"invalid_grant"}"#),
        ScriptedReply::new(503).body(b"<html>503</html>"),
        ScriptedReply::new(502).body(b"<html>502</html>"),
    ] {
        assert_eq!(refusal_for(reply), AuthorizationError::RefreshUnavailable);
    }
}

#[test]
fn a_renewal_nobody_is_waiting_for_reaches_nothing() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"access_token":"access-2","token_type":"Bearer"}"#,
    )));
    let cancel = CancelToken::default();
    cancel.cancel();
    let refusal = block_on(authorizer(&http).refresh(
        &credentials(),
        &RefreshControl {
            budget: Duration::from_secs(5),
            cancel: &cancel,
        },
    ))
    .expect_err("the caller gave up");
    assert_eq!(refusal, AuthorizationError::Cancelled);
    assert!(http.sent().is_empty());
}

#[test]
fn a_renewal_that_outlives_its_budget_is_given_up_on() {
    let http = Arc::new(ScriptedTransport::new());
    let cancel = CancelToken::default();
    let refusal = block_on(within(
        &FixedTimer::on(FixedClock::new()),
        Duration::from_millis(20),
        &cancel,
        std::future::pending::<()>(),
    ))
    .expect_err("the budget ran out");
    assert_eq!(refusal, AuthorizationError::TimedOut);
    assert!(http.sent().is_empty());
}

#[test]
fn a_revocation_offers_both_tokens() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(200))
            .answering(ScriptedReply::new(200)),
    );
    let cancel = CancelToken::default();
    block_on(authorizer(&http).revoke(&credentials(), &cancel)).expect("the revocation");
    let sent = http.sent();
    assert_eq!(sent.len(), 2);
    assert!(body_text(&sent[0]).contains("token_type_hint=refresh_token"));
    assert!(body_text(&sent[1]).contains("token_type_hint=access_token"));
}

#[test]
fn a_refused_revocation_still_offers_the_other_token() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(400))
            .answering(ScriptedReply::new(200)),
    );
    let cancel = CancelToken::default();
    let refusal =
        block_on(authorizer(&http).revoke(&credentials(), &cancel)).expect_err("the issuer refused one of them");
    assert_eq!(refusal, AuthorizationError::RevocationFailed);
    assert_eq!(http.sent().len(), 2);
}

#[test]
fn a_credential_naming_nowhere_to_revoke_it_cannot_be_revoked() {
    let http = Arc::new(ScriptedTransport::new());
    let cancel = CancelToken::default();
    let mut held = credentials();
    held.revocation_endpoint = None;
    let refusal = block_on(authorizer(&http).revoke(&held, &cancel)).expect_err("nowhere to revoke it");
    assert_eq!(refusal, AuthorizationError::RevocationEndpointMissing);
    assert!(http.sent().is_empty());
}

/// The four documents an interactive run reads before the browser opens.
fn interactive_script() -> Arc<ScriptedTransport> {
    Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(registered())
            .answering(issued()),
    )
}

fn run_interactive(
    http: &Arc<ScriptedTransport>,
    opener: &RecordingUrlOpener,
    loopback: &dyn LoopbackOpener,
) -> Result<AuthorizationResult, AuthorizationError> {
    let challenge = Challenge::default();
    let config = config();
    let options = options(&challenge, &config);
    let cancel = CancelToken::default();
    block_on(authorizer(http).authorize_interactive(&options, opener, loopback, &cancel))
}

#[test]
fn an_interactive_run_opens_a_browser_and_catches_what_comes_back() {
    let http = interactive_script();
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let loopback =
        ScriptedLoopback::on_port(45_123).answering(&format!("/callback?code=grant-code&state={}", expected_state()));
    let AuthorizationResult::Credentials(issued) = run_interactive(&http, &opener, &loopback).expect("the exchange")
    else {
        panic!("the exchange produced a credential");
    };
    assert_eq!(issued.access_token.expose(), "access-1");

    let asked = opener.asked();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].starts_with("https://auth.example.com/authorize?"));
    assert!(asked[0].contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A45123%2Fcallback"));
    assert_eq!(
        loopback.openings(),
        vec![Opening {
            port: None,
            path: "/callback".to_owned(),
            acknowledgement: ACKNOWLEDGEMENT.to_owned(),
        }]
    );
}

#[test]
fn an_interactive_run_listens_on_and_redirects_to_a_configured_callback_port() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata())
            .answering(issued()),
    );
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let loopback =
        ScriptedLoopback::on_port(43_127).answering(&format!("/callback?code=grant-code&state={}", expected_state()));
    let challenge = Challenge::default();
    let config = ClientConfig {
        client_id: Some("registered-app".to_owned()),
        callback_port: Some(43_127),
        ..ClientConfig::default()
    };
    let options = options(&challenge, &config);
    let cancel = CancelToken::default();

    let AuthorizationResult::Credentials(issued) =
        block_on(authorizer(&http).authorize_interactive(&options, &opener, &loopback, &cancel)).expect("the exchange")
    else {
        panic!("the exchange produced a credential");
    };

    assert_eq!(issued.client_id.as_deref(), Some("registered-app"));
    assert_eq!(loopback.openings()[0].port, Some(43_127));
    assert!(opener.asked()[0].contains("redirect_uri=http%3A%2F%2Flocalhost%3A43127%2Fcallback"));
    assert!(body_text(&http.sent()[2]).contains("redirect_uri=http%3A%2F%2Flocalhost%3A43127%2Fcallback"));
}

#[test]
fn an_interactive_run_registers_the_port_it_is_listening_on() {
    let http = interactive_script();
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let loopback =
        ScriptedLoopback::on_port(45_123).answering(&format!("/callback?code=grant-code&state={}", expected_state()));
    run_interactive(&http, &opener, &loopback).expect("the exchange");
    let sent = http.sent();
    let document = body_text(&sent[2]);
    assert!(document.contains("http://127.0.0.1:45123/callback"));
}

#[test]
fn a_host_that_will_not_open_a_browser_authorizes_nothing() {
    let http = interactive_script();
    let opener = RecordingUrlOpener::new(LaunchOutcome::Unsupported);
    let loopback = ScriptedLoopback::on_port(45_123);
    assert_eq!(
        run_interactive(&http, &opener, &loopback).expect_err("no browser"),
        AuthorizationError::BrowserNotOpened
    );
}

#[test]
fn a_browser_that_never_comes_back_ends_the_run() {
    let http = interactive_script();
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let loopback = ScriptedLoopback::on_port(45_123);
    assert_eq!(
        run_interactive(&http, &opener, &loopback).expect_err("nobody came back"),
        AuthorizationError::Callback(LoopbackError::TimedOut)
    );
}

#[test]
fn a_host_with_nowhere_to_listen_never_opens_a_browser() {
    let http = interactive_script();
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    assert_eq!(
        run_interactive(&http, &opener, &trogonai_harness_host::NoLoopback).expect_err("nowhere to listen"),
        AuthorizationError::Callback(LoopbackError::Unsupported)
    );
    assert!(opener.asked().is_empty());
    assert!(http.sent().is_empty());
}

#[test]
fn a_person_who_stopped_waiting_is_not_asked_to_come_back() {
    let http = interactive_script();
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let loopback = ScriptedLoopback::on_port(45_123).refusing(LoopbackError::Cancelled);
    assert_eq!(
        run_interactive(&http, &opener, &loopback).expect_err("the caller gave up"),
        AuthorizationError::Cancelled
    );
}

#[test]
fn a_url_with_credentials_in_it_is_not_somewhere_a_token_may_go() {
    assert_eq!(
        validate_request_url("https://user:pass@auth.example.com/token").expect_err("credentials in the URL"),
        AuthorizationError::Insecure
    );
}

#[test]
fn a_redirect_to_the_callback_with_a_query_leads_where_it_should() {
    validate_redirect_target(&format!("{CALLBACK}?code=c"), CALLBACK).expect("the callback");
    validate_redirect_target(CALLBACK, CALLBACK).expect("the callback");
    assert_eq!(
        validate_redirect_target(&format!("{CALLBACK}x?code=c"), CALLBACK).expect_err("a different path"),
        AuthorizationError::InvalidCallback
    );
}

#[test]
fn a_form_percent_encodes_what_would_otherwise_be_a_separator() {
    let mut form = Form::new();
    form.append_text("a", "one two");
    form.append_text("b", "x&y=z");
    assert_eq!(form.body().expose_text(), "a=one%20two&b=x%26y%3Dz");
}

#[test]
fn basic_authentication_is_base64_of_the_encoded_pair() {
    let mut out = SecretBytes::empty();
    base64_standard(&mut out, b"ab:cd");
    assert_eq!(out.expose_text(), "YWI6Y2Q=");
    let mut one = SecretBytes::empty();
    base64_standard(&mut one, b"a");
    assert_eq!(one.expose_text(), "YQ==");
}

struct FixedGrant;

#[async_trait]
impl WorkloadGrantSource for FixedGrant {
    async fn grant(
        &self,
        request: &WorkloadGrantRequest<'_>,
        _cancel: &CancelToken,
    ) -> Result<Credential, AuthorizationError> {
        assert_eq!(request.audience, ISSUER, "the grant is aimed at the issuer");
        Ok(Credential::new("platform-signed-wag").expect("a grant"))
    }
}

/// A server that only takes machine grants publishes no authorization endpoint.
fn workload_server_metadata() -> ScriptedReply {
    ScriptedReply::json(
        r#"{"issuer":"https://auth.example.com",
                "token_endpoint":"https://auth.example.com/token",
                "grant_types_supported":["urn:ietf:params:oauth:grant-type:jwt-bearer"],
                "authorization_grant_profiles_supported":["urn:ietf:params:oauth:grant-profile:wag"]}"#,
    )
}

/// A protected resource and an issuer that takes only machine grants, then
/// whatever `token` the token endpoint answers, if anything is asked.
fn workload_transport(token: Option<ScriptedReply>) -> Arc<ScriptedTransport> {
    let transport = ScriptedTransport::new()
        .answering(resource_metadata())
        .answering(workload_server_metadata());
    Arc::new(match token {
        Some(reply) => transport.answering(reply),
        None => transport,
    })
}

fn run_workload(http: &Arc<ScriptedTransport>) -> Result<AuthorizationResult, AuthorizationError> {
    let challenge = Challenge::default();
    let config = config();
    let cancel = CancelToken::default();
    block_on(authorizer(http).authorize_workload_from(&options(&challenge, &config), &FixedGrant, &[], &cancel))
}

#[test]
fn a_workload_grant_is_traded_for_a_token_without_a_client() {
    let http = workload_transport(Some(ScriptedReply::json(
        r#"{"access_token":"access-wag","token_type":"Bearer","expires_in":300,"scope":"read"}"#,
    )));
    let AuthorizationResult::Credentials(issued) = run_workload(&http).expect("the exchange") else {
        panic!("the exchange produced a credential");
    };
    assert_eq!(issued.access_token.expose(), "access-wag");
    assert_eq!(issued.client_id, None, "no client is named");
    assert!(issued.refresh_token.is_none());
    assert!(issued.authorization_endpoint.is_none());

    let sent = http.sent();
    let token_request = sent.last().expect("a token request");
    assert_eq!(token_request.url, "https://auth.example.com/token");
    assert!(
        !token_request.headers.contains_key("authorization"),
        "no client authentication"
    );
    let body = body_text(token_request);
    assert!(
        body.contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer"),
        "{body}"
    );
    assert!(body.contains("assertion=platform-signed-wag"), "{body}");
    assert!(body.contains("resource=https%3A%2F%2Fmcp.example.com%2Fmcp"), "{body}");
}

#[test]
fn an_issuer_without_the_jwt_bearer_grant_is_not_sent_a_workload_grant() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(resource_metadata())
            .answering(server_metadata()),
    );
    assert_eq!(
        run_workload(&http).err(),
        Some(AuthorizationError::JwtBearerUnsupported)
    );
    assert_eq!(http.sent().len(), 2, "no token request was made");
}

#[test]
fn the_browser_flow_still_needs_an_authorization_endpoint() {
    let http = workload_transport(None);
    assert_eq!(
        run(&http, &config()).err(),
        Some(AuthorizationError::AuthorizationMetadataUnavailable)
    );
}

/// Prints one grant and remembers the command it was asked to run.
struct GrantProgram {
    /// What the program printed, or nothing when its run was cancelled.
    reply: Option<ProcessOutput>,
    seen: std::sync::Mutex<Vec<Command>>,
}

impl GrantProgram {
    fn printing(status: ExitStatus, stdout: &str) -> Arc<Self> {
        Arc::new(Self {
            reply: Some(ProcessOutput {
                status,
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
                completeness: OutputCompleteness::Complete,
            }),
            seen: std::sync::Mutex::default(),
        })
    }

    fn cancelled() -> Arc<Self> {
        Arc::new(Self {
            reply: None,
            seen: std::sync::Mutex::default(),
        })
    }

    fn commands(&self) -> Vec<Command> {
        self.seen.lock().expect("a test lock").clone()
    }
}

#[async_trait]
impl ProcessSpawn for GrantProgram {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        self.seen.lock().expect("a test lock").push(command);
        self.reply.clone().ok_or(ProcessError::Cancelled)
    }
}

fn run_workload_command(
    http: &Arc<ScriptedTransport>,
    program: Option<Arc<GrantProgram>>,
) -> Result<AuthorizationResult, AuthorizationError> {
    let challenge = Challenge::default();
    let config = config();
    let cancel = CancelToken::default();
    let mut authorizer = authorizer(http);
    if let Some(program) = program {
        authorizer = authorizer.with_workload_grant_source(Arc::new(CommandGrantSource::new(program)));
    }
    let command = ["wag-print".to_owned(), "--agent".to_owned(), "ci".to_owned()];
    block_on(authorizer.authorize_workload(&options(&challenge, &config), &command, &cancel))
}

#[test]
fn a_grant_command_is_told_its_audience_and_its_printed_grant_is_sent() {
    let http = workload_transport(Some(ScriptedReply::json(
        r#"{"access_token":"access-wag","token_type":"Bearer","expires_in":300}"#,
    )));
    let program = GrantProgram::printing(ExitStatus::Code(0), "  printed-wag\n");

    let result = run_workload_command(&http, Some(Arc::clone(&program))).expect("the exchange");

    assert!(matches!(result, AuthorizationResult::Credentials(_)));
    let commands = program.commands();
    let [command] = commands.as_slice() else {
        panic!("the grant command ran once: {commands:?}");
    };
    assert_eq!(command.program, "wag-print");
    assert_eq!(command.args, ["--agent", "ci"]);
    assert_eq!(
        command.env.get(constants::WAG_AUDIENCE_VARIABLE).map(String::as_str),
        Some(ISSUER)
    );
    assert_eq!(command.parent_environment, ParentEnvironment::Kept);
    assert_eq!(command.timeout, Some(constants::GRANT_COMMAND_TIMEOUT));
    let body = body_text(http.sent().last().expect("a token request"));
    assert!(body.contains("assertion=printed-wag&"), "the grant is trimmed: {body}");
}

#[test]
fn a_failed_grant_command_sends_no_token_request() {
    let http = workload_transport(None);
    let program = GrantProgram::printing(ExitStatus::Code(1), "printed-wag");

    assert!(matches!(
        run_workload_command(&http, Some(program)),
        Err(AuthorizationError::WorkloadGrantUnavailable(_))
    ));
    assert_eq!(http.sent().len(), 2, "no token request was made");
}

#[test]
fn a_grant_command_that_prints_nothing_sends_no_token_request() {
    let http = workload_transport(None);
    let program = GrantProgram::printing(ExitStatus::Code(0), " \n");

    assert!(matches!(
        run_workload_command(&http, Some(program)),
        Err(AuthorizationError::WorkloadGrantUnavailable(_))
    ));
    assert_eq!(http.sent().len(), 2, "no token request was made");
}

#[test]
fn an_authorizer_that_cannot_run_programs_contacts_nobody() {
    let http = Arc::new(ScriptedTransport::new());

    assert!(matches!(
        run_workload_command(&http, None),
        Err(AuthorizationError::WorkloadGrantUnavailable(_))
    ));
    assert!(http.sent().is_empty());
}

#[test]
fn a_credential_that_names_no_client_is_revoked_without_one() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200)));
    let cancel = CancelToken::default();
    let workload = Credentials {
        client_id: None,
        refresh_token: None,
        ..credentials()
    };

    block_on(authorizer(&http).revoke(&workload, &cancel)).expect("the revocation");

    let sent = http.sent();
    let [request] = sent.as_slice() else {
        panic!("only the access token is offered: {sent:?}");
    };
    let body = body_text(request);
    assert!(body.contains("token_type_hint=access_token"), "{body}");
    assert!(!body.contains("client_id"), "no client is named: {body}");
    assert!(
        !request.headers.contains_key("authorization"),
        "no client authenticates"
    );
}

#[test]
fn a_secret_method_with_no_client_is_refused_before_anything_is_sent() {
    let mut form = Form::new();
    let secret = Credential::new("secret").expect("a secret");
    assert_eq!(
        authenticate_client(&mut form, "client_secret_post", None, Some(&secret)),
        Err(AuthorizationError::ClientSecretMissing)
    );
    assert!(form.body().expose().is_empty());
}

#[test]
fn a_cancelled_grant_command_is_reported_as_cancelled() {
    let http = workload_transport(None);

    assert_eq!(
        run_workload_command(&http, Some(GrantProgram::cancelled())).err(),
        Some(AuthorizationError::Cancelled)
    );
    assert_eq!(http.sent().len(), 2, "no token request was made");
}

#[test]
fn a_workload_token_keeps_held_scopes_and_adds_the_demanded_ones() {
    let http = workload_transport(Some(ScriptedReply::json(
        r#"{"access_token":"access-wag","token_type":"Bearer","expires_in":300}"#,
    )));
    let challenge = Challenge {
        scope: Some("write".to_owned()),
        insufficient_scope: true,
        ..Challenge::default()
    };
    let config = ClientConfig {
        scopes: vec!["read".to_owned()],
        ..config()
    };
    let options = AuthorizationOptions {
        previous_scope: Some("read admin"),
        ..options(&challenge, &config)
    };
    let cancel = CancelToken::default();

    let AuthorizationResult::Credentials(issued) =
        block_on(authorizer(&http).authorize_workload_from(&options, &FixedGrant, &[], &cancel)).expect("the exchange")
    else {
        panic!("the exchange produced a credential");
    };

    let body = body_text(http.sent().last().expect("a token request"));
    assert!(body.contains("scope=read%20admin%20write"), "{body}");
    assert_eq!(issued.scope, "read admin write");
}

#[test]
fn a_grant_command_that_could_not_run_is_an_unavailable_grant() {
    assert!(matches!(
        AuthorizationError::from(ProcessError::Cancelled),
        AuthorizationError::Cancelled
    ));
    for (error, why) in [
        (
            ProcessError::Timeout(Duration::from_secs(1)),
            "the grant command timed out",
        ),
        (
            ProcessError::NotFound("wag".to_owned()),
            "the grant command could not be run",
        ),
        (
            ProcessError::SpawnFailed("denied".to_owned()),
            "the grant command could not be run",
        ),
    ] {
        let AuthorizationError::WorkloadGrantUnavailable(said) = AuthorizationError::from(error) else {
            panic!("a grant command that could not run leaves no grant");
        };
        assert_eq!(said, why);
    }
}
