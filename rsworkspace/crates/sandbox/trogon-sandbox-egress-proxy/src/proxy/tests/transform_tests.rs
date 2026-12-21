//! Connections a transform rule terminates to add a credential, and the
//! records they leave.

use trogon_sandbox_contract::{EgressAllowance, EgressCarriage, EgressCredential, EgressRecord, LeaseId, SecretName};

use super::*;
use crate::egress_record::EgressRecorder;
use crate::secret_substitution::tests::{API_REAL, fixture};
use crate::violation::tests::CollectingSink;
use crate::violation::{ViolationRateLimit, ViolationSink};

const HOSTNAME: &str = "api.example.com";
const TOKEN: &str = "s3cr3t-token";

/// What one request through a `*.example.com` transform rule left behind.
struct Served {
    outcome: ProxyOutcome,
    response: Vec<u8>,
    upstream_saw: String,
}

/// Sends `request` through a transform rule for `*.example.com` that injects
/// `TOKEN`, with the context `extend` returns, to an upstream that answers
/// `200`.
async fn serve_transform(
    request: String,
    extend: impl FnOnce(TlsInterceptContext) -> TlsInterceptContext,
) -> Result<Served, Box<dyn std::error::Error>> {
    install_default_crypto_provider();
    let upstream_ca = build_test_upstream_ca_and_leaf(HOSTNAME)?;
    let upstream_server_config = Arc::new(
        rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![upstream_ca.cert.clone()], upstream_ca.key)?,
    );
    let upstream_acceptor = tokio_rustls::TlsAcceptor::from(upstream_server_config);
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await?;
    let upstream_addr = upstream_listener.local_addr()?;
    let upstream_task = tokio::spawn(async move {
        let (tcp, _) = upstream_listener.accept().await?;
        let mut tls = upstream_acceptor.accept(tcp).await?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = tls.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await?;
        tls.shutdown().await?;
        Ok::<_, TaskError>(buf)
    });

    let ca = SandboxCa::generate(PermittedDomains::for_tests(&["*.example.com"]))?;
    let sandbox_root_pem = ca.root_cert_pem();
    let upstream_tls_config = Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(root_store_from_pem(&upstream_ca.pem)?)
            .with_no_client_auth(),
    );
    let credential_source =
        Arc::new(crate::credential_source::tests::FakeCredentialSource::new().with_token("test-secret", TOKEN));
    let tls_intercept = extend(
        TlsInterceptContext::new(
            ca,
            upstream_tls_config,
            credential_source,
            test_oidc_identity_context()?,
        )
        .with_marking(UpstreamMarking::NotNeeded)
        .with_deadlines(crate::tls_intercept::tests::patient_deadlines()),
    );

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await?;
    let proxy_addr = proxy_listener.local_addr()?;
    let policy = NetworkPolicy::UserDefined {
        rules: vec![trogon_sandbox_contract::DomainRule {
            domain: "*.example.com".parse()?,
            action: trogon_sandbox_contract::DomainRuleAction::Transform(test_credential_transform(vec![])?),
        }],
        allow_ranges: vec![],
        deny_ranges: vec![],
        denied_domains: vec![],
        opaque_tunnels: trogon_sandbox_contract::OpaqueTunnelPolicy::Allow,
        request_rules: vec![],
    };
    let proxy_task = tokio::spawn(async move {
        let (client, _) = proxy_listener.accept().await?;
        io::Result::Ok(
            handle_connection(
                client,
                &policy,
                upstream_addr.ip(),
                upstream_addr.port(),
                &test_resolver(),
                &tls_intercept,
            )
            .await,
        )
    });

    let mut root_store = rustls::RootCertStore::empty();
    let mut reader = std::io::Cursor::new(sandbox_root_pem.into_bytes());
    for cert in rustls_pemfile::certs(&mut reader) {
        root_store.add(cert?)?;
    }
    let client_config = Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth(),
    );
    let connector = tokio_rustls::TlsConnector::from(client_config);
    let tcp = TcpStream::connect(proxy_addr).await?;
    let mut client_tls = connector
        .connect(rustls::pki_types::ServerName::try_from(HOSTNAME)?, tcp)
        .await?;
    let request = request.replace("{port}", &upstream_addr.port().to_string());
    tokio::io::AsyncWriteExt::write_all(&mut client_tls, request.as_bytes()).await?;
    let response = read_fixed_http_response(&mut client_tls).await?;
    client_tls.shutdown().await?;

    Ok(Served {
        outcome: proxy_task.await??,
        response,
        upstream_saw: String::from_utf8(upstream_task.await??)?,
    })
}

#[tokio::test]
async fn transform_matched_sni_connection_injects_credential_into_upstream_request() -> TestResult {
    let served = serve_transform(
        "GET /v2/repo/manifests/latest HTTP/1.1\r\nHost: api.example.com:{port}\r\n\r\n".to_string(),
        |context| context,
    )
    .await?;
    assert!(
        served.response.starts_with(b"HTTP/1.1 200 OK"),
        "expected 200 response, got {:?}",
        served.response
    );
    match served.outcome {
        ProxyOutcome::Completed { .. } => {}
        other => return Err(format!("expected Completed outcome, got {other:?}").into()),
    }
    assert!(
        served
            .upstream_saw
            .to_ascii_lowercase()
            .contains("authorization: s3cr3t-token"),
        "expected injected Authorization header in request upstream saw, got: {}",
        served.upstream_saw
    );
    Ok(())
}

#[tokio::test]
async fn a_request_through_a_transform_rule_is_recorded_with_its_rule_and_binding_but_no_secret() -> TestResult {
    let secrets = fixture()?;
    let sentinel = secrets.api.clone();
    let sink = Arc::new(CollectingSink::default());
    let recorder = Arc::new(EgressRecorder::new(
        LeaseId::new("lease-1"),
        Arc::clone(&sink) as Arc<dyn ViolationSink>,
        ViolationRateLimit::default(),
    ));
    let served = serve_transform(
        format!("GET /v1/items?page=2 HTTP/1.1\r\nHost: api.example.com:{{port}}\r\nX-Api-Key: {sentinel}\r\n\r\n"),
        |context| context.with_secrets(secrets.substitution).with_records(recorder),
    )
    .await?;
    assert!(served.response.starts_with(b"HTTP/1.1 200 OK"), "{:?}", served.response);
    assert!(served.upstream_saw.contains(API_REAL), "{}", served.upstream_saw);

    let payloads: Vec<Vec<u8>> = sink.taken().into_iter().map(|(_, payload)| payload).collect();
    for payload in &payloads {
        let text = String::from_utf8_lossy(payload);
        for secret in [TOKEN, API_REAL, sentinel.as_str(), "page=2"] {
            assert!(!text.contains(secret), "a record carries {secret:?}: {text}");
        }
    }
    let records = payloads
        .iter()
        .map(|payload| serde_json::from_slice::<EgressRecord>(payload))
        .collect::<Result<Vec<_>, _>>()?;
    let rule = EgressAllowance::DomainRule {
        domain: "*.example.com".parse()?,
    };
    let [connection, request] = records.as_slice() else {
        return Err(format!("expected a connection and a request record, got {records:?}").into());
    };
    assert_eq!(connection.request, None);
    assert_eq!(connection.allowed_by, rule);
    assert_eq!(connection.carried, EgressCarriage::Terminated);
    assert_eq!(connection.host.as_deref(), Some(HOSTNAME));

    let sent = request.request.as_ref().ok_or("expected the request")?;
    assert_eq!((sent.method(), sent.target()), ("GET", "/v1/items?\u{2026}"));
    assert_eq!(request.allowed_by, rule);
    assert_eq!(request.bindings, vec![SecretName::new("api")?]);
    assert_eq!(
        request.credential,
        Some(EgressCredential::Transform {
            pull_secret_id: PullSecretId::new("test-secret"),
        })
    );
    Ok(())
}
