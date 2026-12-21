use super::*;
use axum::body::Body;
use axum::http::HeaderValue;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand_core::{OsRng, RngCore as _};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;
use tower::ServiceExt;
use trogon_identity_types::SubjectPrincipal;
use trogon_secrets_client::TenantAccount;
use zeroize::Zeroizing;

mod decision_receipt_tests;
mod native_tests;

const MODEL: &str = "claude-sonnet-4-6";

struct Lease(CancellationToken);

impl SessionAdmissionLease for Lease {
    type Error = std::io::Error;

    fn require_live(&self) -> Result<(), Self::Error> {
        if self.0.is_cancelled() {
            Err(std::io::ErrorKind::PermissionDenied.into())
        } else {
            Ok(())
        }
    }

    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    async fn withdrawn(&self) {
        self.0.cancelled().await
    }
}

struct Fake {
    account: &'static str,
    model: &'static str,
    calls: Arc<AtomicUsize>,
    finish: Arc<Notify>,
}

impl Account for Fake {
    fn accepts(&self, model: &str) -> bool {
        model == self.model
    }
    async fn native(&self, _: &Caller, target: NativeTarget, request: NativeRequest) -> Result<NativeReply, TurnError> {
        assert_eq!(target.connection, self.account);
        self.calls.fetch_add(1, Ordering::SeqCst);
        if target.revision.is_some_and(|rev| rev != 42) {
            return Err(TurnError::Denied);
        }
        if request.stream {
            let finish = self.finish.clone();
            let events = futures_util::stream::unfold(0, move |i| {
                let finish = finish.clone();
                async move {
                    match i {
                        0 => Some((Ok(axum::body::Bytes::from_static(b": ping\n\n")), 1)),
                        1 => {
                            finish.notified().await;
                            Some((
                                Ok(axum::body::Bytes::from_static(b"event: message_stop\ndata: {}\n\n")),
                                2,
                            ))
                        }
                        _ => None,
                    }
                }
            });
            return Ok(NativeReply::Stream(Box::pin(events)));
        }
        Ok(NativeReply::json(request.body))
    }
    async fn count(&self, _: &Caller, turn: TurnRequest<'_>) -> Result<u64, TurnError> {
        assert_eq!(turn.connection, self.account);
        assert_eq!(turn.text, "hello");
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(if self.account == "first" { 7 } else { 11 })
    }
    async fn stream(
        &self,
        _: &Caller,
        turn: TurnRequest<'_>,
        updates: mpsc::Sender<Update>,
    ) -> Result<Update, TurnError> {
        assert_eq!(turn.connection, self.account);
        self.calls.fetch_add(1, Ordering::SeqCst);
        updates.send(Update::Text(self.account.into())).await.unwrap();
        self.finish.notified().await;
        Ok(Update::Complete {
            text: self.account.into(),
            input_tokens: 7,
            output_tokens: 1,
        })
    }
}

struct Fixture {
    router: Router,
    listener: TcpListener,
    authority: String,
    authorization: HeaderValue,
    calls: Arc<AtomicUsize>,
    finish: Arc<Notify>,
    first: CancellationToken,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_mode(Mode::SessionTurn).await
    }

    async fn with_mode(mode: Mode) -> Self {
        Self::configured(mode, None).await
    }

    async fn configured(mode: Mode, standalone: Option<(PersonalProtocol, String)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let authority = listener.local_addr().unwrap().to_string();
        let caller = Caller {
            tenant: TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).unwrap(),
            person: SubjectPrincipal::from_tokens("person", "fixture").unwrap(),
        };
        let mut bytes = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(bytes.as_mut());
        let token = Zeroizing::new(URL_SAFE_NO_PAD.encode(*bytes));
        let mut authorization = HeaderValue::from_str(&format!("Bearer {}", token.as_str())).unwrap();
        authorization.set_sensitive(true);
        let endpoint = MessagesEndpoint::new(
            listener,
            caller,
            Sha256::digest(token.as_bytes()).into(),
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let finish = Arc::new(Notify::new());
        let mut turns = Turns {
            slots: BTreeMap::new(),
            stopped: CancellationToken::new(),
        };
        let first = CancellationToken::new();
        for (account, live) in [("first", first.clone()), ("second", CancellationToken::new())] {
            if standalone.is_some() && account != "first" {
                continue;
            }
            turns
                .register(
                    ("project".into(), account.into()),
                    Fake {
                        account,
                        model: match standalone {
                            Some((PersonalProtocol::Responses, _)) => "gpt-4o-mini",
                            _ => MODEL,
                        },
                        calls: calls.clone(),
                        finish: finish.clone(),
                    },
                    Arc::new(Lease(live)),
                )
                .unwrap();
        }
        let mut endpoint = match mode {
            Mode::SessionTurn => endpoint.with_session_turns(),
            Mode::Native => endpoint,
        };
        endpoint.identity.standalone = standalone;
        let (listener, router) = endpoint.attach(Arc::new(turns));
        Self {
            listener,
            router,
            authority,
            authorization,
            calls,
            finish,
            first,
        }
    }

    fn request(&self, path: &str, account: &str) -> HttpRequest {
        let mut body = json!({"model":MODEL,"messages":[{"role":"user","content":[{"type":"text","text":"hello"}]}]});
        if path == MESSAGES {
            body["stream"] = true.into();
            body["max_tokens"] = 4096.into();
        }
        HttpRequest::post(path)
            .header("host", &self.authority)
            .header("authorization", &self.authorization)
            .header("content-type", "application/json")
            .header("anthropic-version", "2023-06-01")
            .header("x-trogon-project", "project")
            .header("x-trogon-connection", account)
            .header("x-trogon-revision", "42")
            .header("idempotency-key", Uuid::new_v4().to_string())
            .body(Body::from(body.to_string()))
            .unwrap()
    }
    async fn run(&self, req: HttpRequest) -> HttpResponse {
        self.router.clone().oneshot(req).await.unwrap()
    }
}

#[tokio::test]
async fn invalid_identity_and_ambiguous_scope_never_reach_a_worker() {
    let test = Fixture::new().await;
    let other = Fixture::new().await;
    for path in [COUNT, MESSAGES] {
        let mut foreign = test.request(path, "first");
        foreign
            .headers_mut()
            .insert("authorization", other.authorization.clone());
        assert_eq!(test.run(foreign).await.status(), 401);
        for change in 0..9 {
            let mut req = test.request(path, "first");
            let h = req.headers_mut();
            match change {
                0 => {
                    h.remove("authorization");
                }
                1 => {
                    h.append("authorization", test.authorization.clone());
                }
                2 => {
                    h.insert("authorization", HeaderValue::from_static("invalid"));
                }
                3 => {
                    h.append("x-trogon-connection", HeaderValue::from_static("second"));
                }
                4 => {
                    h.remove("x-trogon-revision");
                }
                5 => {
                    h.insert("origin", HeaderValue::from_static("https://example.invalid"));
                }
                6 => {
                    h.insert("host", HeaderValue::from_static("elsewhere.invalid"));
                }
                7 => {
                    h.remove("x-trogon-project");
                }
                _ => {
                    h.remove("anthropic-version");
                }
            }
            let reply = test.run(req).await;
            assert_eq!(reply.status(), if change < 3 { 401 } else { 400 });
            assert_eq!(reply.headers()["x-should-retry"], "false");
        }
        assert_eq!(test.run(test.request(path, "other")).await.status(), 403);
    }
    assert_eq!(test.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn counts_and_streams_reject_unapproved_message_options() {
    let test = Fixture::new().await;
    for path in [MESSAGES, COUNT] {
        for change in 0..8 {
            let mut req = test.request(path, "first");
            let raw = to_bytes(std::mem::take(req.body_mut()), READ_LIMIT).await.unwrap();
            let mut data: Value = serde_json::from_slice(&raw).unwrap();
            match change {
                0 => data["messages"][0]["role"] = "assistant".into(),
                1 => data["model"] = "other".into(),
                2 => data["messages"][0]["content"] = "x".repeat(MAX_TURN_PROMPT_BYTES + 1).into(),
                3 => data["tools"] = json!([]),
                4 => data["messages"][0]["content"][0]["type"] = "image".into(),
                5 => data["stream"] = false.into(),
                6 => data["max_tokens"] = 4097.into(),
                _ => data["messages"][0]["content"][0]["extra"] = true.into(),
            }
            *req.body_mut() = Body::from(data.to_string());
            assert_eq!(test.run(req).await.status(), if change == 1 { 403 } else { 400 });
        }
    }
    let mut req = test.request(MESSAGES, "first");
    req.headers_mut().remove("idempotency-key");
    assert_eq!(test.run(req).await.status(), 400);
    assert_eq!(test.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn stream_stays_on_the_selected_account_while_another_can_count() {
    let test = Fixture::new().await;
    let reply = test.run(test.request(MESSAGES, "first")).await;
    assert_eq!(reply.status(), 200);
    assert_eq!(test.run(test.request(COUNT, "first")).await.status(), 429);
    let count = test.run(test.request(COUNT, "second")).await;
    assert_eq!(count.status(), 200);
    assert_eq!(
        to_bytes(count.into_body(), 1024).await.unwrap(),
        r#"{"input_tokens":11}"#
    );
    test.finish.notify_one();
    let data = String::from_utf8(to_bytes(reply.into_body(), 4096).await.unwrap().to_vec()).unwrap();
    assert!(data.contains(r#""text":"first""#));
    assert!(data.contains("event: message_stop"));
    assert_eq!(test.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn loopback_client_receives_text_while_the_worker_is_waiting_for_confirmation() {
    let test = Fixture::new().await;
    let (parts, body) = test.request(MESSAGES, "first").into_parts();
    let _server = AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(test.listener, test.router).await.unwrap();
    }));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .retry(reqwest::retry::never())
        .build()
        .unwrap();
    let mut response = client
        .post(format!("http://{}{MESSAGES}", test.authority))
        .headers(parts.headers)
        .body(to_bytes(body, READ_LIMIT).await.unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let mut received = Vec::new();
    while !String::from_utf8_lossy(&received).contains(r#""text":"first""#) {
        received.extend_from_slice(&response.chunk().await.unwrap().expect("missing provisional text"));
    }
    assert!(!String::from_utf8_lossy(&received).contains("message_stop"));
    test.finish.notify_one();
    assert!(response.text().await.unwrap().contains("event: message_stop"));
}

#[tokio::test]
async fn withdrawal_terminates_the_active_stream_and_prevents_new_use() {
    let test = Fixture::new().await;
    let reply = test.run(test.request(MESSAGES, "first")).await;
    test.first.cancel();
    let data = String::from_utf8(to_bytes(reply.into_body(), 4096).await.unwrap().to_vec()).unwrap();
    assert!(data.contains("event: error"));
    assert!(!data.contains("event: message_stop"));
    assert_eq!(test.run(test.request(COUNT, "first")).await.status(), 403);
    assert_eq!(test.calls.load(Ordering::SeqCst), 1);
}
