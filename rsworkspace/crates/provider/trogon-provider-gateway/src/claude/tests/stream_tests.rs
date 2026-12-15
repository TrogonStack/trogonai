use std::{net::Ipv4Addr, sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use futures_util::StreamExt as _;
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
    server::TlsStream,
};
use tower::ServiceExt as _;

use crate::claude::{router, transport};

const HOST: &str = "api.anthropic.com";
const DEADLINE: Duration = Duration::from_secs(20);
const BETA: &str = "oauth-2025-04-20,fixture-capability";
const VERSION: &str = "2023-06-01";
const MESSAGES: &str = "/v1/messages?beta=true";
const COUNT: &str = "/v1/messages/count_tokens";
const PROMPT: &str = r#"{ "model":"fixture", "messages":[{"role":"user","content":"hello"}] }"#;
const PING: &[u8] = b"event: ping\ndata: {\"type\":\"ping\"}\n\n";
const STOP: &[u8] = b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

fn synthetic_authorization(path: &str) -> &'static str {
    match path {
        COUNT => "Bearer counter",
        MESSAGES => "Bearer writer",
        _ => unreachable!(),
    }
}

struct Fixture {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    app: Router,
}

impl Fixture {
    async fn new() -> Self {
        trogon_std::tls::install_default_crypto_provider();
        let certified =
            rcgen::generate_simple_self_signed(vec![HOST.to_owned(), "elsewhere.example".to_owned()]).unwrap();
        let key = PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
        let tls = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![certified.cert.der().clone()], key.into())
            .unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = transport()
            .resolve(HOST, address)
            .resolve("elsewhere.example", address)
            .add_root_certificate(reqwest::Certificate::from_der(certified.cert.der()).unwrap())
            .build()
            .unwrap();
        Self {
            listener,
            acceptor: TlsAcceptor::from(Arc::new(tls)),
            app: router(client, 8318),
        }
    }

    async fn post(&self, path: &str) -> Response {
        let request = Request::post(path)
            .header(header::HOST, "127.0.0.1:8318")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, synthetic_authorization(path))
            .header("anthropic-version", VERSION)
            .header("anthropic-beta", BETA)
            .header(header::COOKIE, "fixture=unused")
            .body(Body::from(PROMPT))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        response
    }

    async fn receive(&self, path: &str) -> TlsStream<TcpStream> {
        let (stream, _) = self.listener.accept().await.unwrap();
        let mut reader = BufReader::new(self.acceptor.accept(stream).await.unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(line == format!("POST {path} HTTP/1.1\r\n"));
        let mut headers = Vec::new();
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
        }
        let values = |name: &str| {
            headers
                .iter()
                .filter(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>()
        };
        assert!(values("cookie").is_empty());
        assert!(values("authorization") == [synthetic_authorization(path)]);
        assert!(values("anthropic-beta") == [BETA]);
        assert!(values("anthropic-version") == [VERSION]);
        assert!(values("host") == [HOST]);
        assert!(values("content-type") == ["application/json"]);
        assert!(values("content-length") == [PROMPT.len().to_string().as_str()]);
        let mut body = vec![0; PROMPT.len()];
        reader.read_exact(&mut body).await.unwrap();
        assert!(body == PROMPT.as_bytes());
        reader.into_inner()
    }

    async fn reply(&self, path: &str, status: &str, extra: &str, data: &[u8]) -> Response {
        let upstream = async {
            let mut stream = self.receive(path).await;
            let headers = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra}Set-Cookie: fixture=unused\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                data.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(data).await.unwrap();
            stream.shutdown().await.unwrap();
        };
        let (response, ()) = tokio::join!(self.post(path), upstream);
        response
    }
}

#[tokio::test]
async fn streams_the_ping_before_the_provider_can_finish() {
    timeout(DEADLINE, async {
        let fixture = Fixture::new().await;
        let (received, wait_for_ping) = oneshot::channel();
        let provider = async {
            let mut stream = fixture.receive(MESSAGES).await;
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                PING.len() + STOP.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(PING).await.unwrap();
            stream.flush().await.unwrap();
            wait_for_ping.await.unwrap();
            stream.write_all(STOP).await.unwrap();
            stream.shutdown().await.unwrap();
        };
        let cli = async {
            let response = fixture.post(MESSAGES).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "text/event-stream");
            let mut chunks = response.into_body().into_data_stream();
            let mut data = Vec::new();
            while data.len() < PING.len() {
                data.extend_from_slice(&chunks.next().await.unwrap().unwrap());
            }
            assert_eq!(data, PING);
            received.send(()).unwrap();
            while let Some(chunk) = chunks.next().await {
                data.extend_from_slice(&chunk.unwrap());
            }
            assert_eq!(data, [PING, STOP].concat());
        };
        tokio::join!(provider, cli);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn preserves_count_tokens_json_and_rate_limit_feedback() {
    timeout(DEADLINE, async {
        let fixture = Fixture::new().await;
        let counts = br#"{ "input_tokens": 9 }"#;
        let response = fixture.reply(COUNT, "200 OK", "", counts).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        assert_eq!(to_bytes(response.into_body(), 4096).await.unwrap().as_ref(), counts);

        let error = br#"{"type":"error","error":{"type":"rate_limit_error","message":"try later"}}"#;
        let response = fixture.reply(
            MESSAGES,
            "429 Too Many Requests",
            "Retry-After: 23\r\nX-Should-Retry: false\r\nRequest-Id: fixture\r\nAnthropic-Ratelimit-Unified-Status: rejected\r\n",
            error,
        ).await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[header::RETRY_AFTER], "23");
        assert_eq!(response.headers()["x-should-retry"], "false");
        assert_eq!(response.headers()["request-id"], "fixture");
        assert_eq!(response.headers()["anthropic-ratelimit-unified-status"], "rejected");
        assert_eq!(to_bytes(response.into_body(), 4096).await.unwrap().as_ref(), error);
    }).await.unwrap();
}

#[tokio::test]
async fn rejects_redirect_without_submitting_a_second_request() {
    timeout(DEADLINE, async {
        let fixture = Fixture::new().await;
        let response = fixture
            .reply(
                MESSAGES,
                "302 Found",
                "Location: https://elsewhere.example/v1/messages\r\n",
                b"redirect",
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(response.headers()["x-should-retry"], "false");
        assert!(!response.headers().contains_key(header::LOCATION));
        assert!(
            timeout(Duration::from_millis(100), fixture.listener.accept())
                .await
                .is_err()
        );
    })
    .await
    .unwrap();
}
