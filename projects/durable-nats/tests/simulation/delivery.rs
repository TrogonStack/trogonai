//! Delivery schedules retain the published envelopes across engine loss.
use std::collections::{BTreeMap, BTreeSet};

use durable_nats::pipeline::{ExecuteError, OutboxStatus};
use durable_nats::protocol::{RawRequest, TASK_TIMEOUT_TYPE_LEASE};
use durable_nats::store::kv_key;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::cluster::{create, request, send, settle, Cluster};
use super::engine::{Published, START_TIME_MS};
use super::model::{Bounds, LEASE_TTL_MS};
use super::storage::Fault;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum Interruption {
    Held,
    Messages,
    Timers,
    Process,
    Clear,
}

fn targeted(origin: &str, id: &str) -> RawRequest {
    request(
        origin,
        "promise.create",
        json!({
            "id":id, "timeoutAt":START_TIME_MS + 200_000,
            "tags":{"workflow:target":format!("nats://worker.{origin}")}
        }),
    )
}

fn acquire(origin: &str, pid: &str, version: i32) -> RawRequest {
    request(
        origin,
        "task.acquire",
        json!({"id":"p","ttl":LEASE_TTL_MS,"pid":pid,"version":version}),
    )
}

fn fulfill(origin: &str, version: i32) -> RawRequest {
    request(
        origin,
        "task.fulfill",
        json!({"id":"p","version":version,
        "action":{"kind":"promise.settle","data":{"id":"p","state":"resolved"}}}),
    )
}

impl Cluster {
    pub async fn interrupted(&mut self, interruption: Interruption) {
        let origin = "outbox";
        self.db.drain();
        send(&mut self.nodes[0], &targeted(origin, "p")).await;
        for address in ["nats://first", "nats://second"] {
            let listen = request(
                origin,
                "promise.register_listener",
                json!({"awaited":"p","address":address}),
            );
            send(&mut self.nodes[0], &listen).await;
        }
        self.db.drain();
        let req = settle(origin, "resolved");
        let fault = match interruption {
            Interruption::Held => Fault::HoldOutbox,
            Interruption::Messages => Fault::PartialMessages,
            Interruption::Timers => Fault::PartialTimers,
            Interruption::Process => Fault::CrashAfterPublish,
            Interruption::Clear => Fault::Clear,
        };
        if fault == Fault::CrashAfterPublish {
            let mut future = std::pin::pin!(self.nodes[0].execute(&req, fault, None));
            assert!(futures::poll!(&mut future).is_pending());
        } else {
            let reply = self.nodes[0].execute(&req, fault, None).await.unwrap();
            assert_eq!(reply.status(), 200);
            if fault == Fault::HoldOutbox {
                self.nodes[0].delivery("origin=outbox op=promise.settle client_reply=lost");
            } else {
                assert!(self.nodes[0].recovery.is_scheduled(origin));
            }
        }
        let retained = self.db.state(origin);
        assert_eq!(retained.messages.len(), 2);
        assert_eq!(retained.timeouts.len(), 2);
        assert_eq!(retained.last_settlement_seq, 1);
        let sent = self.db.drain();
        let expected = match interruption {
            Interruption::Held => 0,
            Interruption::Messages => 1,
            Interruption::Timers => 3,
            _ => 4,
        };
        assert_eq!(sent.len(), expected);
        self.replace(0);
        if matches!(interruption, Interruption::Process | Interruption::Clear) {
            assert_eq!(self.nodes[0].recover(origin).await, OutboxStatus::Held);
            assert!(self.db.drain().is_empty());
        }
        self.drain(origin).await;
        let recovered = self.db.drain();
        for msg in retained.messages {
            assert!(recovered.iter().any(|p| matches!(p, Published::Message(m) if m.key == msg.key && m.address == msg.address)));
        }
        for timer in retained.timeouts {
            assert!(recovered.iter().any(|p| matches!(p, Published::Timeout(t) if t.subject == timer.subject && t.op == timer.op)));
        }
        self.db
            .log("redelivery origin=outbox op=promise.settle".into());
        let duplicate = send(&mut self.nodes[0], &req).await;
        assert_eq!(duplicate.body["data"]["promise"]["settlementSeq"], 1);
        assert!(self.db.drain().is_empty());
        assert_eq!(self.db.state(origin).last_settlement_seq, 1);
        self.db.hit("outbox_recovered");
    }

    pub async fn redelivery(&mut self, late: bool, delay: i64) {
        let origin = "delivery";
        self.db.drain();
        send(&mut self.nodes[0], &targeted(origin, "p")).await;
        let offer = self
            .db
            .drain()
            .into_iter()
            .find_map(|item| match item {
                Published::Message(m) => {
                    Some(serde_json::from_str::<Value>(m.message.get()).unwrap())
                }
                _ => None,
            })
            .unwrap();
        let version = offer["data"]["task"]["version"].as_i64().unwrap() as i32;
        let original = acquire(origin, "old", version);
        send(&mut self.nodes[0], &original).await;
        let state = self.db.state(origin);
        let old = state.tasks["p"].version;
        let deadline = state.tasks["p"].timeout_at.unwrap();
        let wake = self
            .db
            .drain()
            .into_iter()
            .find_map(|item| match item {
                Published::Timeout(t) => t
                    .message
                    .and_then(|m| serde_json::from_str::<RawRequest>(m.get()).ok())
                    .filter(|r| r.kind == "task.timeout"),
                _ => None,
            })
            .unwrap();
        let data: Value = serde_json::from_str(wake.data.get()).unwrap();
        assert_eq!(data["type"], TASK_TIMEOUT_TYPE_LEASE);
        assert_eq!(data["timeoutAt"], deadline);
        self.nodes[0].delivery(&format!(
            "origin={origin} op=task.acquire version={version} broker_ack=lost"
        ));
        let mut pending = Some(original);
        self.replace(0);
        if !late {
            self.step_clock(0, 1);
            assert!(self.nodes[0].clock.now() < deadline);
            self.redeliver_acquire(pending.take().unwrap()).await;
            self.db.hit("before_expiry");
        }
        self.step_clock(1, deadline + delay - self.nodes[1].clock.now());
        assert_ne!(self.nodes[1].clock.now(), self.nodes[0].clock.now());
        assert!(self.nodes[1].clock.now() > deadline);
        send(&mut self.nodes[1], &wake).await;
        assert_eq!(self.db.state(origin).tasks["p"].state, "pending");
        self.db.hit("skew_delayed_wake");
        send(&mut self.nodes[1], &acquire(origin, "new", old)).await;
        let new = self.db.state(origin).tasks["p"].version;
        assert!(new > old);
        if let Some(req) = pending {
            self.step_clock(0, deadline + delay - self.nodes[0].clock.now());
            self.redeliver_acquire(req).await;
            self.db.hit("after_expiry");
        }
        self.db.hit("ack_loss_replacement");
        let before = self.db.head(&kv_key(origin));
        let stale = self.nodes[0]
            .execute(&fulfill(origin, old), Fault::Healthy, None)
            .await
            .unwrap();
        assert_eq!(stale.status(), 409);
        send(&mut self.nodes[0], &wake).await;
        assert_eq!(self.db.head(&kv_key(origin)), before);
        assert_eq!(self.db.state(origin).tasks["p"].pid.as_deref(), Some("new"));
        let finish = fulfill(origin, new);
        drop(send(&mut self.nodes[1], &finish).await);
        self.nodes[1].delivery(&format!(
            "origin={origin} op=task.fulfill version={new} broker_ack=ok client_reply=lost"
        ));
        let duplicate = self.nodes[1]
            .execute(&finish, Fault::Healthy, None)
            .await
            .unwrap();
        assert_eq!(duplicate.status(), 409);
        let read = send(
            &mut self.nodes[0],
            &request(origin, "promise.get", json!({"id":"p"})),
        )
        .await;
        assert_eq!(read.body["data"]["promise"]["state"], "resolved");
        assert_eq!(self.db.state(origin).last_settlement_seq, 1);
        self.db.hit("reply_loss");
    }

    async fn redeliver_acquire(&mut self, req: RawRequest) {
        let result = self.nodes[0]
            .execute(&req, Fault::Healthy, None)
            .await
            .unwrap();
        assert_eq!(result.status(), 409);
        self.nodes[0].delivery("redelivery origin=delivery op=task.acquire broker_ack=ok");
    }

    pub async fn isolation(&mut self, stalled: usize) {
        let mut subjects = [BTreeSet::new(), BTreeSet::new()];
        let origins = ["one", "two"];
        for (i, origin) in origins.iter().enumerate() {
            self.db.drain();
            let node = &mut self.nodes[i];
            send(node, &create(origin)).await;
            send(node, &targeted(origin, "waiter")).await;
            let callback = request(
                origin,
                "promise.register_callback",
                json!({"awaiter":"waiter","awaited":"p"}),
            );
            send(node, &callback).await;
            for item in self.db.drain() {
                if let Published::Timeout(t) = item {
                    subjects[i].insert(t.subject);
                }
            }
            assert!(!subjects[i].is_empty());
        }
        assert!(subjects[0].is_disjoint(&subjects[1]));
        let live = 1 - stalled;
        let stopped = origins[stalled];
        let good = origins[live];
        let [a, b] = &mut self.nodes;
        let (slow, fast) = if stalled == 0 { (a, b) } else { (b, a) };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let req = settle(stopped, "rejected");
        let mut blocked_call = std::pin::pin!(slow.execute(&req, Fault::BeforeCommit, Some(tx)));
        let pause = tokio::select! {
            Some(p) = rx.recv() => p,
            _ = &mut blocked_call => panic!("stalled writer did not reach save"),
        };
        let before = self.db.head(&kv_key(stopped));
        // One uninterrupted scheduling turn on the other partition.
        let good_req = settle(good, "resolved");
        {
            let mut healthy_call = std::pin::pin!(send(fast, &good_req));
            assert!(futures::poll!(&mut healthy_call).is_ready());
        }
        let healthy = self.db.state(good);
        assert_eq!(healthy.last_settlement_seq, 1);
        assert_eq!(healthy.tasks["waiter"].resumes, ["p"]);
        assert!(healthy.callbacks.is_empty());
        assert_eq!(self.db.head(&kv_key(stopped)), before);
        let blocked = self.db.state(stopped);
        assert!(blocked.promises["p"].is_pending());
        assert_eq!(blocked.last_settlement_seq, 0);
        assert_eq!(blocked.callbacks["p"], ["waiter"]);
        assert!(blocked.tasks["waiter"].resumes.is_empty());
        let published = self.db.drain();
        assert!(published.iter().any(|p| matches!(p, Published::Timeout(t) if t.op=="purge" && subjects[live].contains(&t.subject))));
        assert!(published.iter().all(
            |p| !matches!(p, Published::Timeout(t) if subjects[stalled].contains(&t.subject))
        ));
        pause.resume.send(()).unwrap();
        assert!(matches!(blocked_call.await, Err(ExecuteError::Save(_))));
        send(fast, &settle(stopped, "rejected")).await;
        assert_eq!(self.db.state(stopped).last_settlement_seq, 1);
        assert_eq!(self.db.state(stopped).promises["p"].state, "rejected");
        assert_eq!(self.db.state(good).promises["p"].state, "resolved");
        self.db.hit("isolated_progress");
    }

    pub async fn cron(&mut self, due: i64, reverse: bool) {
        let origin = "cron";
        self.db.drain();
        let start = self.nodes[0].clock.now();
        let first = (start / 1000 + 1) * 1000;
        let last = first + (due - 1) * 1000;
        let schedule = request(
            origin,
            "schedule.create",
            json!({
                "id":"each", "cron":"* * * * * *", "promiseId":"run-{{.timestamp}}", "promiseTimeout":120_000
            }),
        );
        send(&mut self.nodes[0], &schedule).await;
        let wake = self
            .db
            .drain()
            .into_iter()
            .find_map(|item| match item {
                Published::Timeout(t) => t
                    .message
                    .map(|m| serde_json::from_str::<RawRequest>(m.get()).unwrap()),
                _ => None,
            })
            .unwrap();
        self.step_clock(0, last - start);
        self.nodes[0]
            .execute(&wake, Fault::PartialMessages, None)
            .await
            .unwrap();
        let interrupted = self.db.state(origin);
        let cursor = &interrupted.schedules["each"];
        assert_eq!(cursor.next_run_at, first + 16_000);
        assert_eq!(cursor.catch_up_until, Some(last));
        self.replace(0);
        assert_eq!(self.nodes[0].recover(origin).await, OutboxStatus::Empty);
        let state = self.db.state(origin);
        assert_eq!(state.schedules["each"].next_run_at, last + 1000);
        assert_eq!(state.schedules["each"].catch_up_until, None);
        send(&mut self.nodes[0], &wake).await;
        let mut occurrences = Vec::new();
        let mut identities = BTreeMap::new();
        for item in self.db.drain() {
            if let Published::Message(m) = item {
                let req: RawRequest = serde_json::from_str(m.message.get()).unwrap();
                let at = req.head.debug_time.unwrap();
                assert_eq!(m.key, format!("schedule.timeout:each:{at}"));
                let data: Value = serde_json::from_str(req.data.get()).unwrap();
                assert_eq!(data["timeoutAt"], at + 120_000);
                assert_eq!(data["id"], format!("run-{at}"));
                identities.insert(at, m.key);
                occurrences.push(req);
            }
        }
        assert_eq!(identities.len(), due as usize);
        assert!(occurrences.len() > identities.len());
        if reverse {
            occurrences.reverse();
        } else {
            occurrences.rotate_left(3);
        }
        assert!(occurrences.len() <= Bounds::default().quiesce_rounds);
        for (i, req) in occurrences.iter().enumerate() {
            if i == 2 {
                self.replace(0);
            }
            send(&mut self.nodes[0], req).await;
        }
        let retained = self.db.state(origin);
        assert_eq!(retained.promises.len(), due as usize);
        for at in (first..=last).step_by(1000) {
            let p = &retained.promises[&format!("run-{at}")];
            assert_eq!(p.timeout_at, at + 120_000);
        }
        self.db.hit("cron_reordered_restart");
    }
}
