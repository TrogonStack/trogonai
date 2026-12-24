use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{
    execute_request_with_io, flush_outbox, ExecuteError, ExecuteOptions, OutboxStatus, PipelineIo,
};
use durable_nats::protocol::{OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, VERSION};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::state_blob::check_state_budget;
use durable_nats::store::{Cache, CacheEntry, OriginState, PayloadLimit, StoreError};
use serde_json::{json, value::RawValue, Value};

const ORIGIN: &str = "catchup-origin";
const DUE: i64 = 60_000;

struct AtBudget {
    committed: Mutex<(OriginState, u64)>,
    limit: PayloadLimit,
    published: Mutex<BTreeMap<String, Value>>,
    fail_publish: AtomicBool,
    replace_on_save: Mutex<Option<OriginState>>,
    batches: Mutex<Vec<usize>>,
}

impl AtBudget {
    fn new() -> Self {
        Self::with_param("aGVsbG8=")
    }

    fn with_param(param: &str) -> Self {
        let mut state = OriginState::new(ORIGIN);
        let response = durable_nats::handler::dispatch(
            &mut state,
            &request(
                "schedule.create",
                json!({
                    "id": "every-second", "cron": "* * * * * *",
                    "promiseId": "run-{{.timestamp}}", "promiseTimeout": 120_000,
                    "promiseParam": {"data": param},
                    "promiseTags": {}
                }),
            ),
            None,
            None,
            0,
            false,
        )
        .unwrap();
        let response: Value = serde_json::from_slice(&response).unwrap();
        assert_eq!(response["head"]["status"], 200);
        state.timeouts.clear();
        let limit = PayloadLimit::from_max_payload(8_448);
        check_state_budget(&state, limit).unwrap();
        Self {
            committed: Mutex::new((state, 1)),
            limit,
            published: Mutex::new(BTreeMap::new()),
            fail_publish: AtomicBool::new(false),
            replace_on_save: Mutex::new(None),
            batches: Mutex::new(Vec::new()),
        }
    }

    async fn timeout(&self, recovery: &OutboxRecovery) -> Result<Option<Vec<u8>>, ExecuteError> {
        let token = self.committed.lock().unwrap().0.schedules["every-second"]
            .token
            .clone();
        self.timeout_at(&token, DUE, recovery).await
    }

    async fn timeout_at(
        &self,
        token: &str,
        now: i64,
        recovery: &OutboxRecovery,
    ) -> Result<Option<Vec<u8>>, ExecuteError> {
        let clock = ServerClock::with_local_source(move || now);
        execute_request_with_io(
            self,
            None,
            &mut HashMap::new(),
            ORIGIN,
            &request(
                "schedule.timeout",
                json!({"id": "every-second", "token": token}),
            ),
            ExecuteOptions {
                now,
                headers: None,
                debug: false,
                publish_outbox: true,
                server_url: "",
                retry_ttl: durable_nats::protocol::TASK_RETRY_TTL,
                clock: &clock,
                recovery,
            },
        )
        .await
    }

    fn restarted(&self) -> Self {
        let committed = self.committed.lock().unwrap();
        let encoded = serde_json::to_vec(&committed.0).unwrap();
        Self {
            committed: Mutex::new((serde_json::from_slice(&encoded).unwrap(), committed.1)),
            limit: self.limit,
            published: Mutex::new(self.published.lock().unwrap().clone()),
            fail_publish: AtomicBool::new(false),
            replace_on_save: Mutex::new(None),
            batches: Mutex::new(Vec::new()),
        }
    }

    async fn recover(&self) {
        let clock = ServerClock::with_local_source(|| DUE);
        for _ in 0..16 {
            if flush_outbox(self, &mut HashMap::new(), ORIGIN, &clock).await == OutboxStatus::Empty
            {
                return;
            }
        }
        panic!("persisted catch-up did not finish through recovery");
    }
}

impl PipelineIo for AtBudget {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        let (mut state, revision) = self.committed.lock().unwrap().clone();
        state.retry_ttl = durable_nats::protocol::TASK_RETRY_TTL;
        cache
            .entry(origin.to_owned())
            .or_insert(CacheEntry { state, revision });
        Ok(())
    }

    async fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &OriginState,
        revision: u64,
    ) -> Result<u64, StoreError> {
        check_state_budget(state, self.limit)?;
        let mut committed = self.committed.lock().unwrap();
        if let Some(replacement) = self.replace_on_save.lock().unwrap().take() {
            *committed = (replacement, committed.1 + 1);
            return Err(StoreError::CasConflict);
        }
        if committed.1 != revision {
            return Err(StoreError::CasConflict);
        }
        let next = revision + 1;
        *committed = (state.clone(), next);
        cache.insert(
            origin.to_owned(),
            CacheEntry {
                state: state.clone(),
                revision: next,
            },
        );
        Ok(next)
    }

    async fn publish_messages(&self, messages: &[OutgoingMessage]) -> anyhow::Result<()> {
        if self.fail_publish.swap(false, Ordering::SeqCst) {
            anyhow::bail!("injected publish failure");
        }
        self.batches.lock().unwrap().push(messages.len());
        let mut published = self.published.lock().unwrap();
        for message in messages {
            self.limit.check(message.message.get().as_bytes())?;
            let body: Value = serde_json::from_str(message.message.get())?;
            assert!(message.confirm);
            assert_eq!(body["head"]["workflow:origin"], ORIGIN);
            published.entry(message.key.clone()).or_insert(body);
        }
        Ok(())
    }

    async fn publish_timeouts(&self, _: &[OutgoingTimeout]) -> anyhow::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn large_legal_parameters_resume_after_restart_without_another_cron_delivery() {
    let param = "x".repeat(2_500);
    let io = AtBudget::with_param(&param);
    io.fail_publish.store(true, Ordering::SeqCst);
    let recovery = OutboxRecovery::new();
    io.timeout(&recovery).await.unwrap();
    assert!(recovery.is_scheduled(ORIGIN));
    assert!(io.published.lock().unwrap().is_empty());
    assert!(io.committed.lock().unwrap().0.schedules["every-second"]
        .catch_up_until
        .is_some());

    let restarted = io.restarted();
    restarted.recover().await;

    let published = restarted.published.lock().unwrap();
    assert_eq!(published.len(), 60);
    for fired_at in (1_000..=DUE).step_by(1_000) {
        let body = &published[&format!("schedule.timeout:every-second:{fired_at}")];
        assert_eq!(body["head"]["workflow:debug_time"], fired_at);
        assert_eq!(body["data"]["param"]["data"], param);
    }
    assert!(restarted
        .batches
        .lock()
        .unwrap()
        .iter()
        .filter(|size| **size > 0)
        .all(|size| *size == 1));
    let committed = restarted.committed.lock().unwrap();
    assert!(committed.0.schedules["every-second"]
        .catch_up_until
        .is_none());
    assert_eq!(
        committed.0.schedules["every-second"].next_run_at,
        DUE + 1_000
    );
    assert!(committed.0.messages.is_empty());
    check_state_budget(&committed.0, restarted.limit).unwrap();
}

#[tokio::test]
async fn a_competing_delete_and_recreate_cancels_only_the_old_pending_catch_up() {
    let io = AtBudget::new();
    io.fail_publish.store(true, Ordering::SeqCst);
    let recovery = OutboxRecovery::new();
    io.timeout(&recovery).await.unwrap();
    let mut replacement = io.committed.lock().unwrap().0.clone();
    let old_token = replacement.schedules["every-second"].token.clone();
    let accepted_prefix = replacement.messages.len();
    assert!(accepted_prefix > 0 && accepted_prefix < 60);
    for (kind, data) in [
        ("schedule.delete", json!({"id": "every-second"})),
        (
            "schedule.create",
            json!({"id": "every-second", "cron": "* * * * * *", "promiseId": "new-{{.timestamp}}", "promiseTimeout": 120_000}),
        ),
    ] {
        let response = durable_nats::handler::dispatch(
            &mut replacement,
            &request(kind, data),
            None,
            None,
            DUE,
            false,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&response).unwrap()["head"]["status"],
            200
        );
    }
    let new_token = replacement.schedules["every-second"].token.clone();
    assert_ne!(old_token, new_token);
    *io.replace_on_save.lock().unwrap() = Some(replacement);

    io.recover().await;
    io.timeout_at(&old_token, DUE, &recovery).await.unwrap();

    assert_eq!(io.published.lock().unwrap().len(), accepted_prefix);
    let committed = io.committed.lock().unwrap();
    assert_eq!(committed.0.schedules["every-second"].token, new_token);
    assert_eq!(
        committed.0.schedules["every-second"].next_run_at,
        DUE + 1_000
    );
    assert!(committed.0.schedules["every-second"]
        .catch_up_until
        .is_none());
}

#[tokio::test]
async fn a_year_of_missed_seconds_persists_intent_after_bounded_work() {
    let io = AtBudget::new();
    let recovery = OutboxRecovery::new();
    let token = io.committed.lock().unwrap().0.schedules["every-second"]
        .token
        .clone();
    let year = 365 * 24 * 60 * 60 * 1_000;

    io.timeout_at(&token, year, &recovery).await.unwrap();

    let published = io.published.lock().unwrap();
    assert!(!published.is_empty() && published.len() <= 144);
    let committed = io.committed.lock().unwrap();
    assert_eq!(
        committed.0.schedules["every-second"].catch_up_until,
        Some(year)
    );
    assert!(committed.0.schedules["every-second"].next_run_at < year);
    assert!(recovery.is_scheduled(ORIGIN));
    check_state_budget(&committed.0, io.limit).unwrap();
}

#[tokio::test]
async fn one_occurrence_that_cannot_fit_is_still_rejected_without_publication() {
    let io = AtBudget::with_param(&"x".repeat(5_000));
    let token = io.committed.lock().unwrap().0.schedules["every-second"]
        .token
        .clone();
    let before = serde_json::to_value(&io.committed.lock().unwrap().0).unwrap();

    let result = io.timeout_at(&token, 1_000, &OutboxRecovery::new()).await;

    assert!(matches!(
        result,
        Err(ExecuteError::StateTooLarge { limit: 8_192, .. })
    ));
    assert_eq!(
        serde_json::to_value(&io.committed.lock().unwrap().0).unwrap(),
        before
    );
    assert!(io.published.lock().unwrap().is_empty());
}

fn request(kind: &str, data: Value) -> RawRequest {
    RawRequest {
        kind: kind.into(),
        head: RequestHead {
            corr_id: "catchup-budget".into(),
            version: VERSION.into(),
            origin: ORIGIN.into(),
            debug_time: None,
        },
        data: RawValue::from_string(data.to_string()).unwrap(),
    }
}

#[tokio::test]
async fn missed_cron_occurrences_progress_without_exceeding_the_existing_state_budget() {
    let io = AtBudget::new();
    let recovery = OutboxRecovery::new();
    let before = io.committed.lock().unwrap().0.schedules["every-second"].next_run_at;
    assert_eq!(before, 1_000);
    let first = io.timeout(&recovery).await;
    let second = io.timeout(&recovery).await;
    let after = io.committed.lock().unwrap().0.schedules["every-second"].next_run_at;
    assert!(first.is_ok() && second.is_ok(),
        "a legal schedule must make bounded progress instead of permanently rejecting its backlog: first={first:?}, second={second:?}, before={before}, after={after}");

    let published = io.published.lock().unwrap();
    assert_eq!(published.len(), 60);
    for fired_at in (1_000..=DUE).step_by(1_000) {
        let message = &published[&format!("schedule.timeout:every-second:{fired_at}")];
        assert_eq!(message["head"]["workflow:debug_time"], fired_at);
        assert_eq!(message["data"]["id"], format!("run-{fired_at}"));
        assert_eq!(message["data"]["timeoutAt"], fired_at + 120_000);
        assert_eq!(message["data"]["param"]["data"], "aGVsbG8=");
    }
    let committed = io.committed.lock().unwrap();
    assert_eq!(committed.0.schedules["every-second"].last_run_at, Some(DUE));
    assert_eq!(
        committed.0.schedules["every-second"].next_run_at,
        DUE + 1_000
    );
    assert!(committed.0.messages.is_empty());
    check_state_budget(&committed.0, io.limit).unwrap();
}
