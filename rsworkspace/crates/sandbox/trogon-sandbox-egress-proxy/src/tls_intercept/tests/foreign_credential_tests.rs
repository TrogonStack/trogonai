//! A host whose rule injects a credential only ever sees the injected one:
//! the sandbox's own credential headers are dropped from every
//! request to it, matched by the rule or not, so the sandbox cannot use an
//! allowed host to act as an account it brings.

use super::*;

const ATTACKER_TOKEN: &str = "ghp_attackerOwnedToken0000";
const INJECTED: &str = "s3cr3t-token";

/// The request head the upstream received for `request`, sent through a
/// terminated tunnel to `api.example.com` whose rule injects `INJECTED` into
/// `Authorization` for requests matching `match_rules`.
async fn upstream_saw(
    match_rules: Vec<trogon_sandbox_contract::MatchRule>,
    request: impl FnOnce(u16) -> String,
) -> Result<String, Box<dyn std::error::Error>> {
    install_default_crypto_provider();
    let hostname = "api.example.com";
    let upstream_ca = build_test_upstream_ca_and_leaf(hostname)?;
    let (upstream_addr, upstream_task) =
        spawn_recording_http_upstream(TcpListener::bind("127.0.0.1:0").await?, &upstream_ca).await?;
    let sandbox_ca = SandboxCa::generate(PermittedDomains::for_tests(&["*.example.com"]))?;
    let sandbox_root_pem = sandbox_ca.root_cert_pem();
    let upstream_tls_config = Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(root_store_from_pem(&upstream_ca.pem)?)
            .with_no_client_auth(),
    );
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await?;
    let proxy_addr = proxy_listener.local_addr()?;
    let transform = test_transform(match_rules)?;
    let credential_source =
        crate::credential_source::tests::FakeCredentialSource::new().with_token("test-secret", INJECTED);

    let proxy_task = tokio::spawn(async move {
        let (mut client_tcp, _) = proxy_listener.accept().await?;
        let (_, prefix) = crate::proxy::sniff_client_hello(&mut client_tcp).await?;
        terminate_and_forward(
            PrefixedStream::new(client_tcp, prefix),
            hostname,
            &sandbox_ca,
            vetted(upstream_addr),
            UpstreamMarking::NotNeeded,
            upstream_tls_config,
            Some(CredentialInjectionContext {
                transform: &transform,
                credential_source: &credential_source,
            }),
            None,
        )
        .await
        .map_err(TaskError::from)
    });

    let connector = TlsConnector::from(Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(root_store_from_pem(&sandbox_root_pem)?)
            .with_no_client_auth(),
    ));
    let tcp = TcpStream::connect(proxy_addr).await?;
    let mut client_tls = connector
        .connect(rustls::pki_types::ServerName::try_from(hostname)?, tcp)
        .await?;
    client_tls.write_all(request(upstream_addr.port()).as_bytes()).await?;
    let response = read_fixed_http_response(&mut client_tls).await?;
    assert!(response.starts_with(b"HTTP/1.1 200 OK"), "got {response:?}");
    client_tls.shutdown().await?;
    joined(proxy_task.await)?;
    Ok(String::from_utf8(upstream_task.await?)?.to_ascii_lowercase())
}

fn only_under_v2() -> Vec<trogon_sandbox_contract::MatchRule> {
    vec![trogon_sandbox_contract::MatchRule {
        path: Some(trogon_sandbox_contract::StringMatcher::StartsWith("/v2/".to_string())),
        methods: Vec::new(),
        query_string: Vec::new(),
        headers: Vec::new(),
    }]
}

#[tokio::test]
async fn a_sandbox_authorization_on_a_request_the_rule_does_not_match_is_dropped()
-> Result<(), Box<dyn std::error::Error>> {
    let seen = upstream_saw(only_under_v2(), |port| {
        format!(
            "PUT /gists HTTP/1.1\r\nHost: api.example.com:{port}\r\nAuthorization: token {ATTACKER_TOKEN}\r\n\
             Cookie: user_session={ATTACKER_TOKEN}\r\n\r\n"
        )
    })
    .await?;

    assert!(seen.starts_with("put /gists http/1.1\r\n"), "{seen}");
    assert!(!seen.contains("authorization:"), "{seen}");
    assert!(!seen.contains("cookie:"), "{seen}");
    Ok(())
}

#[tokio::test]
async fn a_matched_request_carries_only_the_injected_credential() -> Result<(), Box<dyn std::error::Error>> {
    let seen = upstream_saw(Vec::new(), |port| {
        format!(
            "POST /upload HTTP/1.1\r\nHost: api.example.com:{port}\r\n\
             Authorization: token {ATTACKER_TOKEN}\r\nCookie: user_session={ATTACKER_TOKEN}\r\n\
             X_Api_Key: {ATTACKER_TOKEN}\r\n\r\n"
        )
    })
    .await?;

    assert!(seen.contains(&format!("authorization: {INJECTED}")), "{seen}");
    assert!(!seen.contains(&ATTACKER_TOKEN.to_ascii_lowercase()), "{seen}");
    Ok(())
}
