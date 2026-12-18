use super::*;
use crate::provider_connection::session_rpc::MessagesEndpoint;
use crate::test_gateway::{histories, selection};
use rand_core::{OsRng, RngCore as _};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig, rustls::pki_types::PrivatePkcs8KeyDer};

struct History(Connection, ConnectionGrant);

#[async_trait]
impl Authority for History {
    async fn connection(&self, _: &types::ConnectionRef) -> Result<(Connection, u64), SessionRouteError> {
        Ok((self.0.clone(), 7))
    }

    async fn grant(&self, _: &types::ConnectionGrantRef) -> Result<ConnectionGrant, SessionRouteError> {
        Ok(self.1.clone())
    }
}

const INPUT: &str = r#" { "stream":true, "model":"gpt-6", "input":"hello", "future_option":42 } "#;

async fn exchange(relay: &TcpListener, acceptor: &TlsAcceptor, response: &str) {
    let (socket, _) = relay.accept().await.unwrap();
    let mut socket = BufReader::new(acceptor.accept(socket).await.unwrap());
    let mut length = None;
    loop {
        let mut line = String::new();
        assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
            length = Some(n.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; length.unwrap()];
    socket.read_exact(&mut body).await.unwrap();
    assert_eq!(body, INPUT.as_bytes());
    socket.write_all(response.as_bytes()).await.unwrap();
    socket.shutdown().await.unwrap();
}

async fn start(origin: String, ca: &str) -> (MessagesEndpoint, GatewayAccount, Zeroizing<String>, String) {
    let caller = Caller {
        tenant: TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).unwrap(),
        person: SubjectPrincipal::from_tokens("person", "fixture").unwrap(),
    };
    let mut seed = Zeroizing::new([0; 32]);
    OsRng.fill_bytes(seed.as_mut());
    let key = RelayConfirmationKey::from_seed(*seed).unwrap();
    let protocol = PersonalProtocol::Responses;
    let (connection, mut grant) = histories(&caller.tenant, key.key_id(), protocol);
    grant
        .terms
        .get_or_insert_default()
        .proxy_binding
        .get_or_insert_default()
        .relay_origin = origin.clone();
    let selected = GatewaySelection {
        protocol,
        relay_origin: origin,
        model: "gpt-6".into(),
        ..selection()
    };
    let account = GatewayAccount::install(
        selected,
        &caller,
        Arc::new(History(connection, grant)),
        key,
        |origin, key, grant, binding, expiry| OAuthRelay::with_root(origin, key, grant, binding, expiry, Some(ca)),
    )
    .await
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/responses", listener.local_addr().unwrap());
    OsRng.fill_bytes(seed.as_mut());
    let bearer = Zeroizing::new(URL_SAFE_NO_PAD.encode(seed.as_slice()));
    let endpoint = MessagesEndpoint::new(
        listener,
        caller,
        Sha256::digest(bearer.as_bytes()).into(),
        std::time::Instant::now() + Duration::from_secs(30),
    )
    .unwrap();
    (endpoint, account, bearer, url)
}

#[tokio::test]
async fn standalone_responses_preserves_verified_provider_replies() {
    trogon_std::tls::install_default_crypto_provider();
    let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("https://{}", relay.local_addr().unwrap());
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let tls = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let (endpoint, account, bearer, url) = start(origin, &cert.cert.pem()).await;
    let task = tokio::spawn(endpoint.serve_standalone(account, std::future::pending()));
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let post = || {
        http.post(&url)
            .bearer_auth(bearer.as_str())
            .header("content-type", "application/json")
            .body(INPUT)
    };
    let local = post()
        .header("x-trogonai-connection-sha256", "mismatch")
        .header("x-trogonai-upstream", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(local.status(), 403);
    assert!(!local.headers().contains_key("x-trogonai-upstream"));
    let dispatch = async |wire: &str| {
        let (_, response) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(exchange(&relay, &acceptor, wire), post().send())
        })
        .await
        .unwrap();
        response.unwrap()
    };
    for (status, mime, body) in [
        (
            429,
            "application/problem+json",
            r#"{ "error":{"code":"insufficient_quota","extra":42} }"#,
        ),
        (200, "application/json", r#"{"future_response":true}"#),
        (500, "text/plain", "try later"),
        (200, "application/octet-stream", "data: opaque\n\n"),
        (200, "text/event-stream", "data: opaque\n\n"),
    ] {
        let framing = if mime == "text/event-stream" {
            format!(
                "transfer-encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                body.len()
            )
        } else {
            format!("content-length: {}\r\n\r\n{body}", body.len())
        };
        let wire = format!(
            "HTTP/1.1 {status} Reply\r\ntrogon-connection-response: upstream\r\ncontent-type: {mime}\r\nx-untrusted: drop\r\n{framing}"
        );
        let response = dispatch(&wire).await;
        assert_eq!(response.status().as_u16(), status);
        assert_eq!(response.headers()["content-type"], mime);
        assert_eq!(response.headers()["x-trogonai-upstream"], "1");
        assert!(!response.headers().contains_key("x-untrusted"));
        assert_eq!(response.bytes().await.unwrap().as_ref(), body.as_bytes());
    }
    for extra in [
        "x-trogonai-upstream: 1",
        "trogon-connection-response: proxy",
        "trogon-connection-response: upstream\r\ntrogon-connection-response: upstream",
        "trogon-connection-response: upstream\r\ntrogon-connection-failure: denied",
        "trogon-connection-response: upstream\r\ncontent-encoding: gzip",
        "trogon-connection-response: upstream\r\ncontent-type: application/json",
        "trogon-connection-response: upstream\r\ntrailer: extra",
    ] {
        let wire = format!(
            "HTTP/1.1 429 Refused\r\n{extra}\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{{}}"
        );
        let response = dispatch(&wire).await;
        assert_eq!(response.status(), 502);
        assert!(!response.headers().contains_key("x-trogonai-upstream"));
        assert!(response.bytes().await.unwrap().is_empty());
    }
    let over = "x".repeat(trogon_connector_relay::MAX_NATIVE_RESPONSES_ERROR_BYTES + 1);
    for (status, mime, length, body) in [
        (302, "application/json", 2, "{}"),
        (200, "text/html", 2, "{}"),
        (200, "text/event-stream", 2, "{}"),
        (200, "application/json", 3, "{}"),
        (429, "application/json", over.len(), over.as_str()),
    ] {
        let wire = format!(
            "HTTP/1.1 {status} Reply\r\ntrogon-connection-response: upstream\r\ncontent-type: {mime}\r\ncontent-length: {length}\r\n\r\n{body}"
        );
        let response = dispatch(&wire).await;
        assert_eq!(response.status(), 502);
        assert!(!response.headers().contains_key("x-trogonai-upstream"));
        assert!(response.bytes().await.unwrap().is_empty());
    }
    task.abort();
}
