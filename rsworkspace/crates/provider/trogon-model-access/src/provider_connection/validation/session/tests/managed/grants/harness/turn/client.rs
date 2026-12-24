use super::{Caller, TurnRequest};
use crate::provider_connection::session_rpc::MessagesEndpoint;
use crate::provider_connection::validation::session::tests::{AUTHORITY_LIFETIME, managed::native};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand_core::{OsRng, RngCore as _};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::time::Instant;
use tokio::net::TcpListener;
use zeroize::Zeroizing;

pub(super) struct Http {
    origin: String,
    client: reqwest::Client,
    auth: Zeroizing<String>,
}

pub(super) async fn test_endpoint(caller: &Caller) -> (MessagesEndpoint, Http) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let mut bytes = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(bytes.as_mut());
    let auth = Zeroizing::new(URL_SAFE_NO_PAD.encode(*bytes));
    let endpoint = MessagesEndpoint::new(
        listener,
        Caller {
            tenant: caller.tenant.clone(),
            person: caller.person.clone(),
        },
        Sha256::digest(auth.as_bytes()).into(),
        Instant::now() + AUTHORITY_LIFETIME,
    )
    .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .retry(reqwest::retry::never())
        .build()
        .unwrap();
    (endpoint, Http { origin, client, auth })
}

impl Http {
    fn post(&self, request: TurnRequest<'_>, suffix: &str, revision: u64) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}/v1/messages{suffix}", self.origin))
            .bearer_auth(self.auth.as_str())
            .header("anthropic-version", "2023-06-01")
            .header("x-trogon-project", request.project)
            .header("x-trogon-connection", request.connection)
            .header("x-trogon-revision", revision)
            .header("idempotency-key", request.id.to_string())
    }

    pub(super) async fn native(&self, request: TurnRequest<'_>) {
        let denied = self
            .post(request, "?beta=true", u64::MAX)
            .header("content-type", "application/json")
            .body(native::FIRST)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 403);
        for (suffix, input, expected) in [
            ("/count_tokens", native::COUNT, native::TOKENS),
            ("", native::FIRST, native::TOOL),
            ("", native::FOLLOW_UP, native::ANSWER),
        ] {
            let response = self
                .client
                .post(format!("{}/v1/messages{suffix}?beta=true", self.origin))
                .bearer_auth(self.auth.as_str())
                .header("content-type", "application/json")
                .header("anthropic-version", "2023-06-01")
                .header("anthropic-beta", "feature-one")
                .body(input)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            assert_eq!(response.bytes().await.unwrap(), expected.as_bytes());
        }
    }

    pub(super) async fn count(&self, request: TurnRequest<'_>, model: &str) {
        let payload = json!({"model":model,"messages":[{"role":"user","content":request.text}]});
        let stale = self
            .post(request, "/count_tokens", u64::MAX)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(stale.status(), 403);
        let reply = self
            .post(request, "/count_tokens", request.revision.as_u64())
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 200);
        assert_eq!(reply.json::<Value>().await.unwrap(), json!({"input_tokens":3}));
    }

    pub(super) async fn stream(&self, request: TurnRequest<'_>, model: &str) {
        let payload = json!({
            "model":model,"messages":[{"role":"user","content":request.text}],"stream":true,"max_tokens":4096
        });
        let stale = self.post(request, "", u64::MAX).json(&payload).send().await.unwrap();
        assert_eq!(stale.status(), 403);
        let response = self
            .post(request, "", request.revision.as_u64())
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        let text = response.text().await.unwrap();
        let frames = text
            .lines()
            .filter_map(|s| s.strip_prefix("data: "))
            .map(|data| serde_json::from_str::<Value>(data).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(frames[0]["message"]["model"], model);
        assert_eq!(frames[2]["delta"]["text"], "h");
        assert_eq!(frames[3]["delta"]["text"], "i");
        assert_eq!(frames[5]["usage"], json!({"input_tokens":3,"output_tokens":1}));
        assert_eq!(frames[6]["type"], "message_stop");
        assert_eq!(frames.len(), 7);
        let repeat = self
            .post(request, "", request.revision.as_u64())
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(repeat.status(), 409);
        assert_eq!(repeat.headers()["x-should-retry"], "false");
    }
}
