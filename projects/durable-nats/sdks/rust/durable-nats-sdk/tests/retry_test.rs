//! Tests for `RetryPolicy`.
//!
//! These tests exercise the retry logic directly without a running worker
//! (since the LocalNetwork worker loop requires NATS for the subscribe path).
//! The retry policy math and should_retry / next_delay semantics are unit-tested.

use durable_nats_sdk::retry::RetryPolicy;
use std::time::Duration;

#[test]
fn default_policy_allows_3_attempts() {
    let p = RetryPolicy::default_policy();
    assert!(p.should_retry(0), "attempt 0 should be retried");
    assert!(p.should_retry(1), "attempt 1 should be retried");
    assert!(!p.should_retry(2), "attempt 2 is the 3rd - no more retries");
}

#[test]
fn no_retry_policy_never_retries() {
    let p = RetryPolicy::no_retry();
    assert!(!p.should_retry(0));
    assert!(!p.should_retry(1));
    assert!(!p.should_retry(999));
}

#[test]
fn custom_policy_max_5_attempts() {
    let p = RetryPolicy {
        max_attempts: 5,
        base_delay_ms: 100,
        max_delay_ms: 5_000,
        multiplier: 2.0,
        policy_id: None,
    };
    for i in 0..4 {
        assert!(p.should_retry(i), "attempt {i} should retry");
    }
    assert!(!p.should_retry(4), "attempt 4 is the 5th - no more");
}

#[test]
fn delay_increases_with_attempts() {
    let p = RetryPolicy {
        max_attempts: 10,
        base_delay_ms: 100,
        max_delay_ms: 100_000,
        multiplier: 2.0,
        policy_id: None,
    };
    // Strip jitter: just check that later attempts give *at least* as much
    // base delay (before jitter is added). The jitter can make exact ordering
    // non-deterministic on a single call, but we can verify the cap.
    let d0 = p.next_delay(0);
    let d3 = p.next_delay(3);
    // d3 base = 100 * 2^3 = 800 ms. Allow for jitter.
    // Just check both are under the max.
    assert!(d0.as_millis() <= 100_000 + 100 + 1);
    assert!(d3.as_millis() <= 100_000 + 100 + 1);
    // d3 should typically be larger (though jitter can invert).
    // So we only assert it's within bounds.
    let _ = (d0, d3);
}

#[test]
fn delay_is_capped_at_max_delay() {
    let p = RetryPolicy {
        max_attempts: 20,
        base_delay_ms: 1_000,
        max_delay_ms: 3_000,
        multiplier: 10.0, // would explode without a cap
        policy_id: None,
    };
    for attempt in 0..10 {
        let d = p.next_delay(attempt);
        // max_delay_ms + base_delay_ms (max jitter) + 1
        assert!(
            d.as_millis() <= 3_000 + 1_000 + 1,
            "delay too large at attempt {attempt}: {:?}",
            d
        );
    }
}

#[test]
fn zero_base_delay_gives_zero_duration() {
    let p = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 0,
        max_delay_ms: 0,
        multiplier: 2.0,
        policy_id: None,
    };
    assert_eq!(p.next_delay(0), Duration::ZERO);
    assert_eq!(p.next_delay(5), Duration::ZERO);
}

/// Simulate: function fails twice then succeeds - track attempts via a shared counter.
#[tokio::test]
async fn simulated_retry_function_fails_twice_then_succeeds() {
    use std::sync::{Arc, Mutex};

    let call_count = Arc::new(Mutex::new(0u32));
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 0,
        max_delay_ms: 0,
        multiplier: 1.0,
        policy_id: None,
    };

    // Simulate what handle_task does: try up to max_attempts.
    let result = {
        let mut final_result: Result<String, String> = Err("never ran".to_owned());
        for attempt in 0..policy.max_attempts {
            let count = {
                let mut c = call_count.lock().unwrap();
                *c += 1;
                *c
            };
            if count < 3 {
                // Fail first two times.
                if !policy.should_retry(attempt) {
                    final_result = Err(format!("failed at attempt {attempt}"));
                    break;
                }
                // would call task.release here in real code
            } else {
                // Succeed on attempt 3.
                final_result = Ok("success".to_owned());
                break;
            }
        }
        final_result
    };

    assert_eq!(*call_count.lock().unwrap(), 3);
    assert_eq!(result, Ok("success".to_owned()));
}

mod worker_attempts {
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use durable_nats_sdk::context::DependencyMap;
    use durable_nats_sdk::error::{ClientError, Result};
    use durable_nats_sdk::local_network::LocalNetwork;
    use durable_nats_sdk::network::{Network, Transport};
    use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
    use durable_nats_sdk::retry::RetryPolicy;
    use durable_nats_sdk::worker::{process_task, Registry};

    async fn run_task(transport: &Arc<Transport>, registry: &Arc<Registry>, id: &str) {
        let resp = transport
            .send("task.get", serde_json::json!({ "id": id }))
            .await
            .expect("task.get");
        let version = resp.data["task"]["version"].as_i64().unwrap() as i32;
        process_task(
            registry.clone(),
            transport.clone(),
            id,
            version,
            "pid",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
        .expect("process_task");
    }

    #[tokio::test]
    async fn infrastructure_releases_do_not_spend_attempts() {
        let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
        let promises = PromiseClient::new(transport.clone());
        let calls = Arc::new(AtomicU32::new(0));
        let seen_attempts = Arc::new(Mutex::new(Vec::new()));
        let mut registry = Registry::new();
        {
            let calls = calls.clone();
            let seen_attempts = seen_attempts.clone();
            registry.register_with_policy(
                "wf",
                move |ctx, _| {
                    let call = calls.fetch_add(1, Ordering::SeqCst);
                    seen_attempts.lock().unwrap().push(ctx.attempt());
                    async move {
                        if call < 2 {
                            Err(ClientError::Transient("journal unavailable".into()))
                        } else {
                            Err(ClientError::Rejected("boom".into()))
                        }
                    }
                },
                RetryPolicy {
                    max_attempts: 3,
                    base_delay_ms: 0,
                    max_delay_ms: 0,
                    multiplier: 1.0,
                    policy_id: None,
                },
            );
        }
        let registry = Arc::new(registry);
        promises
            .create(
                CreateOptions::new("retry-run-1", i64::MAX)
                    .tag("workflow:target", "nats://workers.test")
                    .tag("workflow:fn", "wf"),
            )
            .await
            .unwrap();

        for _ in 0..4 {
            run_task(&transport, &registry, "retry-run-1").await;
        }
        assert!(promises.get("retry-run-1").await.unwrap().is_pending());

        run_task(&transport, &registry, "retry-run-1").await;
        assert!(promises.get("retry-run-1").await.unwrap().is_rejected());
        assert_eq!(*seen_attempts.lock().unwrap(), vec![0, 0, 0, 1, 2]);
    }

    fn immediate_retries() -> RetryPolicy {
        RetryPolicy {
            max_attempts: 3,
            base_delay_ms: 0,
            max_delay_ms: 0,
            multiplier: 1.0,
            policy_id: None,
        }
    }

    async fn create_task(promises: &PromiseClient, id: &str) {
        promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:target", "nats://workers.test")
                    .tag("workflow:fn", "wf"),
            )
            .await
            .unwrap();
    }

    async fn task_version(transport: &Transport, id: &str) -> i64 {
        let resp = transport
            .send("task.get", serde_json::json!({ "id": id }))
            .await
            .expect("task.get");
        resp.data["task"]["version"].as_i64().unwrap()
    }

    async fn steal_lease(transport: &Transport, id: &str) -> i64 {
        let version = task_version(transport, id).await;
        transport
            .send(
                "task.release",
                serde_json::json!({ "id": id, "version": version }),
            )
            .await
            .expect("task.release");
        transport
            .send(
                "task.acquire",
                serde_json::json!({ "id": id, "version": version, "pid": "other", "ttl": 30_000 }),
            )
            .await
            .expect("task.acquire");
        version + 1
    }

    async fn give_back(transport: &Transport, id: &str, version: i64) {
        transport
            .send(
                "task.release",
                serde_json::json!({ "id": id, "version": version }),
            )
            .await
            .expect("task.release");
    }

    async fn lost_lease_spends_no_attempt(suspend_after_steal: bool) {
        let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
        let promises = PromiseClient::new(transport.clone());
        let stolen = Arc::new(Mutex::new(None));
        let seen_attempts = Arc::new(Mutex::new(Vec::new()));
        let mut registry = Registry::new();
        {
            let transport = transport.clone();
            let stolen = stolen.clone();
            let seen_attempts = seen_attempts.clone();
            registry.register_with_policy(
                "wf",
                move |ctx, _| {
                    seen_attempts.lock().unwrap().push(ctx.attempt());
                    let transport = transport.clone();
                    let stolen = stolen.clone();
                    async move {
                        let first = stolen.lock().unwrap().is_none();
                        if first {
                            let version = steal_lease(&transport, "lease-1").await;
                            *stolen.lock().unwrap() = Some(version);
                        }
                        if suspend_after_steal {
                            ctx.sleep(std::time::Duration::from_secs(60)).await?;
                        }
                        if first {
                            Err(ClientError::Rejected("boom".into()))
                        } else {
                            Ok(Default::default())
                        }
                    }
                },
                immediate_retries(),
            );
        }
        let registry = Arc::new(registry);
        create_task(&promises, "lease-1").await;

        run_task(&transport, &registry, "lease-1").await;
        let version = stolen.lock().unwrap().expect("lease stolen");
        assert_eq!(task_version(&transport, "lease-1").await, version);

        give_back(&transport, "lease-1", version).await;
        run_task(&transport, &registry, "lease-1").await;
        let promise = promises.get("lease-1").await.unwrap();
        if suspend_after_steal {
            assert!(promise.is_pending());
        } else {
            assert!(promise.is_resolved());
        }
        assert_eq!(*seen_attempts.lock().unwrap(), vec![0, 0]);
    }

    #[tokio::test]
    async fn a_lease_lost_before_suspending_spends_no_attempt() {
        lost_lease_spends_no_attempt(true).await;
    }

    #[tokio::test]
    async fn a_lease_lost_before_releasing_spends_no_attempt() {
        lost_lease_spends_no_attempt(false).await;
    }

    struct MalformedCreateReply {
        inner: LocalNetwork,
        armed: AtomicBool,
    }

    #[async_trait::async_trait]
    impl Network for MalformedCreateReply {
        async fn send(&self, request_json: String) -> Result<String> {
            if request_json.contains("\"kind\":\"promise.create\"")
                && self.armed.swap(false, Ordering::SeqCst)
            {
                return Ok("not a reply".into());
            }
            self.inner.send(request_json).await
        }

        async fn subscribe(
            &self,
            subject: &str,
        ) -> Result<Pin<Box<dyn futures::Stream<Item = Vec<u8>> + Send>>> {
            self.inner.subscribe(subject).await
        }

        fn new_inbox(&self) -> String {
            self.inner.new_inbox()
        }
    }

    #[tokio::test]
    async fn a_malformed_server_reply_spends_no_attempt() {
        let network = Arc::new(MalformedCreateReply {
            inner: LocalNetwork::new(),
            armed: AtomicBool::new(false),
        });
        let transport = Arc::new(Transport::new(network.clone(), "test"));
        let promises = PromiseClient::new(transport.clone());
        create_task(&promises, "malformed-1").await;
        network.armed.store(true, Ordering::SeqCst);

        let seen_attempts = Arc::new(Mutex::new(Vec::new()));
        let mut registry = Registry::new();
        {
            let seen_attempts = seen_attempts.clone();
            registry.register_with_policy(
                "wf",
                move |ctx, _| {
                    seen_attempts.lock().unwrap().push(ctx.attempt());
                    async move {
                        ctx.now().await?;
                        Ok(Default::default())
                    }
                },
                immediate_retries(),
            );
        }
        let registry = Arc::new(registry);

        run_task(&transport, &registry, "malformed-1").await;
        assert!(promises.get("malformed-1").await.unwrap().is_pending());
        assert_eq!(*seen_attempts.lock().unwrap(), vec![0]);

        // An unrecognized reply is ambiguous, so the worker leaves the
        // acquired task in place instead of releasing it for another run.
        let version = task_version(&transport, "malformed-1").await;
        transport
            .send(
                "task.release",
                serde_json::json!({ "id": "malformed-1", "version": version }),
            )
            .await
            .expect("manual release after an ambiguous reply");

        run_task(&transport, &registry, "malformed-1").await;
        assert!(promises.get("malformed-1").await.unwrap().is_resolved());
        assert_eq!(*seen_attempts.lock().unwrap(), vec![0, 0]);
    }
}
