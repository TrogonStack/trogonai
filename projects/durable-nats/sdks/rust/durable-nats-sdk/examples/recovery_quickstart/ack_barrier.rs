//! Pause the worker after the engine commits but before the SDK receives the reply.

use std::fs::{self, OpenOptions};
use std::future::pending;
use std::io::Write;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{Network, NetworkConnectionState};
use durable_nats_sdk::wire::{DurablePromise, ResponseEnvelope};
use futures::Stream;
use serde_json::Value;

pub(super) fn withhold_ack(
    network: Arc<dyn Network>,
    child_id: String,
    dir: PathBuf,
) -> Arc<dyn Network> {
    Arc::new(AckBarrier {
        network,
        child_id,
        dir,
    })
}

struct AckBarrier {
    network: Arc<dyn Network>,
    child_id: String,
    dir: PathBuf,
}

struct Settlement {
    kind: String,
    corr_id: String,
}

impl Settlement {
    fn requested(request: &str, child_id: &str) -> Option<Self> {
        let request: Value = serde_json::from_str(request).ok()?;
        let kind = request["kind"].as_str()?;
        let data = &request["data"];
        let settle = match kind {
            "promise.settle" => data,
            "task.fulfill"
                if data["id"] == child_id && data["action"]["kind"] == "promise.settle" =>
            {
                &data["action"]["data"]
            }
            _ => return None,
        };
        if settle["id"] != child_id || settle["state"] != "resolved" {
            return None;
        }
        Some(Self {
            kind: kind.to_owned(),
            corr_id: request["head"]["corrId"].as_str()?.to_owned(),
        })
    }

    fn committed(&self, response: &str, child_id: &str) -> bool {
        let Ok(reply) = serde_json::from_str::<ResponseEnvelope>(response) else {
            return false;
        };
        // A successful settle can return a previously rejected promise.
        reply.kind == self.kind
            && reply.head.corr_id == self.corr_id
            && reply.head.status == 200
            && serde_json::from_value::<DurablePromise>(reply.data["promise"].clone())
                .is_ok_and(|p| p.id == child_id && p.is_resolved() && p.settled_at.is_some())
    }
}

impl AckBarrier {
    fn signal(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let staging = self.dir.join("settled.tmp");
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&staging)?;
        file.write_all(self.child_id.as_bytes())?;
        file.sync_all()?;
        // Publish the complete ID without replacing evidence from a prior run.
        fs::hard_link(&staging, self.dir.join("settled"))?;
        fs::remove_file(staging)
    }
}

#[async_trait::async_trait]
impl Network for AckBarrier {
    async fn send(&self, request_json: String) -> Result<String> {
        let settlement = Settlement::requested(&request_json, &self.child_id);
        let response = self.network.send(request_json).await?;
        if settlement.is_some_and(|s| s.committed(&response, &self.child_id)) {
            self.signal()
                .map_err(|e| ClientError::Terminal(format!("cannot signal settlement: {e}")))?;
            return pending().await;
        }
        Ok(response)
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.network.subscribe(subject).await
    }

    async fn queue_subscribe(
        &self,
        subject: &str,
        group: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.network.queue_subscribe(subject, group).await
    }

    async fn flush(&self) -> Result<()> {
        self.network.flush().await
    }

    fn new_inbox(&self) -> String {
        self.network.new_inbox()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        self.network.connection_state()
    }

    fn routing_origin(&self) -> Option<&str> {
        self.network.routing_origin()
    }

    fn retry_accounting_capability(&self) -> Option<bool> {
        self.network.retry_accounting_capability()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use durable_nats_sdk::network::{LocalNetwork, Transport};
    use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
    use serde_json::json;

    #[test]
    fn queued_fulfillment_requires_the_matching_resolved_child_and_reply() {
        let id = "order/0";
        let mut request = json!({
            "kind":"task.fulfill", "head":{"corrId":"outer"},
            "data":{"id":id,"version":1,"action":{
                "kind":"promise.settle","head":{"corrId":"inner"},
                "data":{"id":id,"state":"resolved","value":{}}
            }}
        });
        let settlement = Settlement::requested(&request.to_string(), id).unwrap();
        let reply = json!({
            "kind":"task.fulfill", "head":{"corrId":"outer","version":"v","status":200},
            "data":{"promise":{"id":id,"state":"resolved","param":{},"value":{},
                "tags":{},"createdAt":1,"timeoutAt":3,"settledAt":2}}
        });
        assert!(settlement.committed(&reply.to_string(), id));
        for (path, value) in [
            ("/head/status", json!(409)),
            ("/head/corrId", json!("inner")),
            ("/kind", json!("promise.settle")),
            ("/data/promise/id", json!("order")),
            ("/data/promise/state", json!("rejected")),
            ("/data/promise/settledAt", Value::Null),
        ] {
            let mut changed = reply.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert!(!settlement.committed(&changed.to_string(), id), "{path}");
        }
        request["data"]["action"]["data"]["state"] = json!("rejected");
        assert!(Settlement::requested(&request.to_string(), id).is_none());
        request["data"]["action"]["data"]["state"] = json!("resolved");
        request["data"]["action"]["data"]["id"] = json!("other");
        assert!(Settlement::requested(&request.to_string(), id).is_none());
    }

    #[tokio::test]
    async fn inline_reply_is_pending_while_the_committed_promise_is_readable() {
        let dir = std::env::temp_dir().join(format!("ack-barrier-{:016x}", rand::random::<u64>()));
        let id = "order/0";
        let network = withhold_ack(Arc::new(LocalNetwork::new()), id.into(), dir.clone());
        let client = PromiseClient::new(Arc::new(Transport::new(network, "example")));
        for name in ["other", id] {
            client
                .create(CreateOptions::new(name, i64::MAX))
                .await
                .unwrap();
        }
        client.resolve_empty("other").await.unwrap();
        assert!(!dir.join("settled").exists());
        let settle = client.resolve_empty(id);
        tokio::pin!(settle);
        tokio::select! {
            _ = &mut settle => panic!("settlement reply reached worker"),
            _ = async {
                while !dir.join("settled").exists() {
                    tokio::task::yield_now().await;
                }
            } => (),
            _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => panic!("missing settlement signal"),
        }
        assert_eq!(fs::read_to_string(dir.join("settled")).unwrap(), id);
        assert!(client.get(id).await.unwrap().is_resolved());
        fs::remove_dir_all(dir).unwrap();
    }
}
