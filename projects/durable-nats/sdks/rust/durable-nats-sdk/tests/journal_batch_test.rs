use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use durable_nats_sdk::durable::{DurableEngine, EffectsCache};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{LocalNetwork, Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use futures::Stream;
use serde_json::{json, Value};

#[derive(Clone, Copy)]
enum Mode {
    Current,
    IgnoreLimit,
    RejectLimit,
    Short,
    WrongId,
    TooMany,
    NullTail,
}

struct Probe {
    inner: LocalNetwork,
    mode: Mode,
    requests: Mutex<Vec<(String, bool)>>,
}

#[async_trait]
impl Network for Probe {
    async fn send(&self, raw: String) -> Result<String> {
        let mut request: Value = serde_json::from_str(&raw).unwrap();
        if request["kind"] != "promise.get" {
            return self.inner.send(raw).await;
        }
        let id = request["data"]["id"].as_str().unwrap().to_string();
        let batch = request["data"].get("journalLimit").is_some();
        self.requests.lock().unwrap().push((id, batch));
        if !batch {
            return self.inner.send(raw).await;
        }
        assert_eq!(request["data"]["journalLimit"], 32);
        match self.mode {
            Mode::RejectLimit => {
                return Err(ClientError::ServerError {
                    code: 400,
                    message: "unknown field journalLimit".into(),
                })
            }
            Mode::IgnoreLimit => {
                request["data"]
                    .as_object_mut()
                    .unwrap()
                    .remove("journalLimit");
            }
            Mode::Short => request["data"]["journalLimit"] = json!(2),
            _ => {}
        }
        let response = self.inner.send(request.to_string()).await?;
        let mut reply: Value = serde_json::from_str(&response).unwrap();
        if reply["head"]["status"] == 200 {
            match self.mode {
                Mode::WrongId => reply["data"]["journalTail"][0]["id"] = json!("other/1"),
                Mode::TooMany => {
                    reply["data"]["journalTail"] = json!(vec![reply["data"]["promise"].clone(); 32])
                }
                Mode::NullTail => reply["data"]["journalTail"] = Value::Null,
                _ => {}
            }
        }
        Ok(reply.to_string())
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.inner.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }
}

async fn journal(mode: Mode, count: u32) -> (Arc<Probe>, DurableEngine) {
    let probe = Arc::new(Probe {
        inner: LocalNetwork::new(),
        mode,
        requests: Mutex::new(vec![]),
    });
    let transport = Arc::new(Transport::new(probe.clone(), "test"));
    let promises = PromiseClient::new(transport.clone());
    for index in (0..count).chain([count + 1]) {
        promises
            .create(CreateOptions::new(format!("run/a/{index}"), i64::MAX))
            .await
            .unwrap();
    }
    (probe, DurableEngine::new(transport))
}

#[tokio::test]
async fn journal_batches_stop_at_first_gap_and_include_pending_promises() {
    for count in [0, 32, 65] {
        let (probe, engine) = journal(Mode::Current, count).await;
        let cache = EffectsCache::new();
        assert_eq!(engine.load_cache("run/a", &cache).await.unwrap(), count);
        assert_eq!(cache.journal_len().await, count);
        assert!(cache.get(&format!("run/a/{}", count + 1)).await.is_none());
        for index in 0..count {
            assert_eq!(
                cache.get(&format!("run/a/{index}")).await.unwrap().state,
                "pending"
            );
        }
        let starts: Vec<_> = (0..count)
            .step_by(32)
            .chain([count])
            .map(|n| (format!("run/a/{n}"), true))
            .collect();
        assert_eq!(*probe.requests.lock().unwrap(), starts);
    }
}

#[tokio::test]
async fn short_pages_and_legacy_engines_do_not_truncate_recovery() {
    for (mode, expected) in [
        (Mode::IgnoreLimit, 6),
        (Mode::RejectLimit, 7),
        (Mode::Short, 4),
    ] {
        let (probe, engine) = journal(mode, 5).await;
        let cache = EffectsCache::new();
        assert_eq!(engine.load_cache("run/a", &cache).await.unwrap(), 5);
        let requests = probe.requests.lock().unwrap();
        assert_eq!(requests.len(), expected);
        if matches!(mode, Mode::RejectLimit) {
            assert!(requests[1..].iter().all(|(_, batch)| !batch));
        }
    }
}

#[tokio::test]
async fn reject_invalid_journal_page_before_caching_any_of_it() {
    for mode in [Mode::WrongId, Mode::TooMany, Mode::NullTail] {
        let (_, engine) = journal(mode, 3).await;
        let cache = EffectsCache::new();
        let error = engine.load_cache("run/a", &cache).await.unwrap_err();
        assert!(error.is_ambiguous_reply());
        assert!(cache.get("run/a/0").await.is_none());
    }
}
