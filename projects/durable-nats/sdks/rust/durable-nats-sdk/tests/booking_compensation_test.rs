//! Booking compensation: reserve a seat, charge a card, and release the seat
//! when a later step fails. All tests run against `LocalNetwork`, so a
//! replacement worker is a fresh deterministic attempt over the same journal.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{LocalNetwork, Network, Transport};
use durable_nats_sdk::promises::{task_release, CreateOptions, PromiseClient};
use durable_nats_sdk::wire::{DurablePromise, Value};
use durable_nats_sdk::worker::{process_task, RegistrationOptions, Registry};
use futures::Stream;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context as LayerContext, SubscriberExt};
use tracing_subscriber::Layer;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct BookingRequest {
    seat: String,
    card: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ReserveRequest {
    key: String,
    seat: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ChargeRequest {
    key: String,
    seat: String,
    card: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ReleaseRequest {
    key: String,
    seat: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ReconcileRequest {
    key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChargeOutcome {
    Charged,
    Declined,
}

#[derive(Debug, Serialize, Deserialize)]
enum ChargeLookup {
    Committed,
    ConfirmedAbsent,
    Unknown,
}

#[derive(Default)]
struct ProviderState {
    calls: Vec<String>,
    events: Vec<String>,
    reservations: HashMap<String, String>,
    charges: HashMap<String, ChargeOutcome>,
    receipts: HashMap<String, String>,
    releases: HashSet<String>,
    confirmed_absent: HashSet<String>,
}

#[derive(Default)]
struct BookingProvider {
    state: Mutex<ProviderState>,
    declined: AtomicBool,
}

impl BookingProvider {
    fn reserve(&self, key: &str, seat: &str) -> String {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("reserve {key}"));
        if let Some(existing) = state.reservations.get(key) {
            return existing.clone();
        }
        state.events.push("reserve".to_owned());
        state.reservations.insert(key.to_owned(), seat.to_owned());
        seat.to_owned()
    }

    fn charge(&self, key: &str) -> std::result::Result<String, ()> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("charge {key}"));
        if let Some(outcome) = state.charges.get(key) {
            return match outcome {
                ChargeOutcome::Charged => Ok(state
                    .receipts
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| format!("receipt:{key}"))),
                ChargeOutcome::Declined => Err(()),
            };
        }
        let outcome = if self.declined.load(Ordering::SeqCst) {
            ChargeOutcome::Declined
        } else {
            ChargeOutcome::Charged
        };
        state.charges.insert(key.to_owned(), outcome);
        state.events.push("charge".to_owned());
        match outcome {
            ChargeOutcome::Charged => {
                let receipt = format!("receipt:{key}");
                state.receipts.insert(key.to_owned(), receipt.clone());
                Ok(receipt)
            }
            ChargeOutcome::Declined => Err(()),
        }
    }

    fn release(&self, key: &str) {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("release {key}"));
        if state.releases.contains(key) {
            return;
        }
        state.events.push("release".to_owned());
        state.releases.insert(key.to_owned());
    }

    fn reconcile(&self, key: &str) -> ChargeLookup {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("reconcile {key}"));
        state.events.push("reconcile".to_owned());
        match state.charges.get(key) {
            Some(ChargeOutcome::Charged) => ChargeLookup::Committed,
            Some(ChargeOutcome::Declined) => ChargeLookup::ConfirmedAbsent,
            None if state.confirmed_absent.contains(key) => ChargeLookup::ConfirmedAbsent,
            None => ChargeLookup::Unknown,
        }
    }

    fn record_charge(&self, key: &str) {
        let mut state = self.state.lock().unwrap();
        state.charges.insert(key.to_owned(), ChargeOutcome::Charged);
        state
            .receipts
            .insert(key.to_owned(), format!("receipt:{key}"));
    }

    fn calls(&self) -> Vec<String> {
        self.state.lock().unwrap().calls.clone()
    }

    fn events(&self) -> Vec<String> {
        self.state.lock().unwrap().events.clone()
    }
}

struct CleanupGuard {
    ctx: Context,
    drops: Arc<Mutex<Vec<String>>>,
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        drop(self.ctx.step("release-seat", Vec::new()));
        self.drops.lock().unwrap().push("cleanup-guard".to_owned());
        tracing::warn!(target: "booking-drop-probe", "cleanup guard dropped");
    }
}

// booking-workflow:start
async fn booking_workflow(ctx: Context, args: Vec<Value>) -> Result<Value> {
    let request: BookingRequest = codec::decode(&args[0])?
        .ok_or_else(|| ClientError::Terminal("missing booking request".to_owned()))?;
    let reserve_key = format!("{}/reserve", ctx.corr_id());
    let charge_key = format!("{}/charge", ctx.corr_id());
    let release_key = format!("{}/release", ctx.corr_id());

    let reserve = ReserveRequest {
        key: reserve_key,
        seat: request.seat,
    };
    let seat: String = codec::decode(
        &ctx.step("reserve-seat", vec![codec::encode(&reserve)?])
            .await?,
    )?
    .ok_or_else(|| ClientError::Terminal("reserve returned no seat".to_owned()))?;

    let charge = ChargeRequest {
        key: charge_key.clone(),
        seat: seat.clone(),
        card: request.card,
    };
    match ctx.step("charge-card", vec![codec::encode(&charge)?]).await {
        Ok(value) => {
            let receipt: String = codec::decode(&value)?
                .ok_or_else(|| ClientError::Terminal("charge returned no receipt".to_owned()))?;
            Ok(codec::encode(&json!({
                "status": "booked",
                "seat": seat,
                "receipt": receipt,
            }))?)
        }
        Err(ClientError::Interrupted { .. }) => {
            let reconcile = ReconcileRequest {
                key: charge_key.clone(),
            };
            let lookup: Option<ChargeLookup> = codec::decode(
                &ctx.step("reconcile-charge", vec![codec::encode(&reconcile)?])
                    .await?,
            )?;
            match lookup {
                Some(ChargeLookup::Committed) => {
                    return codec::encode(&json!({
                        "status": "booked",
                        "seat": seat,
                        "reconciled": true,
                    }));
                }
                Some(ChargeLookup::Unknown) | None => {
                    return codec::encode(&json!({
                        "status": "payment_unknown",
                        "seat": seat,
                        "chargeKey": charge_key,
                    }));
                }
                Some(ChargeLookup::ConfirmedAbsent) => {}
            }
            let release = ReleaseRequest {
                key: release_key.clone(),
                seat: seat.clone(),
            };
            ctx.step("release-seat", vec![codec::encode(&release)?])
                .await?;
            Ok(codec::encode(&json!({
                "status": "cancelled",
                "seat": seat,
                "seatReleased": true,
            }))?)
        }
        Err(ClientError::Rejected(_)) => {
            let release = ReleaseRequest {
                key: release_key.clone(),
                seat: seat.clone(),
            };
            ctx.step("release-seat", vec![codec::encode(&release)?])
                .await?;
            Ok(codec::encode(&json!({
                "status": "cancelled",
                "seat": seat,
                "seatReleased": true,
            }))?)
        }
        Err(error) => Err(error),
    }
}
// booking-workflow:end

async fn detached_booking_workflow(ctx: Context, args: Vec<Value>) -> Result<Value> {
    let request: BookingRequest = codec::decode(&args[0])?
        .ok_or_else(|| ClientError::Terminal("missing booking request".to_owned()))?;
    let reserve = ReserveRequest {
        key: format!("{}/reserve", ctx.corr_id()),
        seat: request.seat,
    };
    let seat: String = codec::decode(
        &ctx.step("reserve-seat", vec![codec::encode(&reserve)?])
            .await?,
    )?
    .ok_or_else(|| ClientError::Terminal("reserve returned no seat".to_owned()))?;
    let charge = ChargeRequest {
        key: format!("{}/charge", ctx.corr_id()),
        seat: seat.clone(),
        card: request.card,
    };
    match ctx.step("charge-card", vec![codec::encode(&charge)?]).await {
        Ok(_) => Ok(codec::encode(&json!({"status": "booked", "seat": seat}))?),
        Err(ClientError::Rejected(_)) => {
            let release = ReleaseRequest {
                key: format!("{}/release", ctx.corr_id()),
                seat: seat.clone(),
            };
            ctx.detached("release-seat", vec![codec::encode(&release)?])
                .await?;
            Ok(codec::encode(&json!({
                "status": "cancelled",
                "seat": seat,
                "seatReleased": false,
            }))?)
        }
        Err(error) => Err(error),
    }
}

async fn drop_workflow(
    ctx: Context,
    _args: Vec<Value>,
    drops: Arc<Mutex<Vec<String>>>,
) -> Result<Value> {
    let _guard = CleanupGuard {
        ctx: ctx.clone(),
        drops,
    };
    let reserve = ReserveRequest {
        key: format!("{}/reserve", ctx.corr_id()),
        seat: "12A".to_owned(),
    };
    ctx.step("reserve-seat", vec![codec::encode(&reserve)?])
        .await?;
    ctx.external(&format!("{}/approval", ctx.corr_id())).await?;
    codec::encode(&json!({"status": "booked"}))
}

fn decode_arg<T: DeserializeOwned>(args: &[Value]) -> Result<T> {
    let value = args
        .first()
        .ok_or_else(|| ClientError::Terminal("missing child argument".to_owned()))?;
    codec::decode(value)?.ok_or_else(|| ClientError::Terminal("missing child argument".to_owned()))
}

fn register_effects(
    registry: &mut Registry,
    provider: Arc<BookingProvider>,
    charge_idempotent: bool,
) {
    let reserve_provider = provider.clone();
    registry.register("reserve-seat", move |_ctx, args| {
        let provider = reserve_provider.clone();
        async move {
            let request: ReserveRequest = decode_arg(&args)?;
            let seat = provider.reserve(&request.key, &request.seat);
            codec::encode(&seat)
        }
    });

    let charge_provider = provider.clone();
    registry.register_with_options(
        "charge-card",
        move |_ctx, args| {
            let provider = charge_provider.clone();
            async move {
                let request: ChargeRequest = decode_arg(&args)?;
                match provider.charge(&request.key) {
                    Ok(receipt) => Ok(codec::encode(&receipt)?),
                    Err(()) => Err(ClientError::Rejected("card declined".to_owned())),
                }
            }
        },
        RegistrationOptions::new().idempotent(charge_idempotent),
    );

    let release_provider = provider.clone();
    registry.register("release-seat", move |_ctx, args| {
        let provider = release_provider.clone();
        async move {
            let request: ReleaseRequest = decode_arg(&args)?;
            provider.release(&request.key);
            Ok(Value::default())
        }
    });

    registry.register("reconcile-charge", move |_ctx, args| {
        let provider = provider.clone();
        async move {
            let request: ReconcileRequest = decode_arg(&args)?;
            codec::encode(&provider.reconcile(&request.key))
        }
    });
}

fn booking_registry(provider: Arc<BookingProvider>, charge_idempotent: bool) -> Arc<Registry> {
    let mut registry = Registry::new();
    register_effects(&mut registry, provider, charge_idempotent);
    registry.register("booking", booking_workflow);
    Arc::new(registry)
}

fn detached_registry(provider: Arc<BookingProvider>) -> Arc<Registry> {
    let mut registry = Registry::new();
    register_effects(&mut registry, provider, true);
    registry.register("detached-booking", detached_booking_workflow);
    Arc::new(registry)
}

fn drop_registry(provider: Arc<BookingProvider>, drops: Arc<Mutex<Vec<String>>>) -> Arc<Registry> {
    let mut registry = Registry::new();
    register_effects(&mut registry, provider, true);
    registry.register("drop-booking", move |ctx, args| {
        let drops = drops.clone();
        async move { drop_workflow(ctx, args, drops).await }
    });
    Arc::new(registry)
}

type FailPredicate = Box<dyn Fn(&str, &serde_json::Value) -> bool + Send + Sync>;

struct Flaky {
    inner: LocalNetwork,
    fail: FailPredicate,
}

#[async_trait]
impl Network for Flaky {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: serde_json::Value = serde_json::from_str(&request_json).unwrap();
        if (self.fail)(
            request["kind"].as_str().unwrap(),
            request.get("data").unwrap_or(&serde_json::Value::Null),
        ) {
            return Err(ClientError::NetworkError(anyhow::anyhow!(
                "injected worker crash"
            )));
        }
        self.inner.send(request_json).await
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

fn flaky(fail: impl Fn(&str, &serde_json::Value) -> bool + Send + Sync + 'static) -> Arc<Flaky> {
    Arc::new(Flaky {
        inner: LocalNetwork::new(),
        fail: Box::new(fail),
    })
}

struct Harness {
    transport: Arc<Transport>,
    promises: PromiseClient,
}

impl Harness {
    fn new() -> Self {
        Self::over(Arc::new(LocalNetwork::new()))
    }

    fn over(network: Arc<dyn Network>) -> Self {
        let transport = Arc::new(Transport::new(network, "test"));
        Self {
            promises: PromiseClient::new(transport.clone()),
            transport,
        }
    }

    async fn start(&self, id: &str, fn_name: &str, request: &BookingRequest) {
        self.promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .param(codec::encode(request).unwrap())
                    .tag("workflow:target", "nats://workers.test")
                    .tag("workflow:fn", fn_name),
            )
            .await
            .expect("create root");
    }

    async fn task(&self, id: &str) -> (String, i32) {
        let response = self
            .transport
            .send("task.get", json!({ "id": id }))
            .await
            .expect("task.get");
        (
            response.data["task"]["state"].as_str().unwrap().to_owned(),
            response.data["task"]["version"].as_i64().unwrap() as i32,
        )
    }

    async fn run(&self, registry: &Arc<Registry>, id: &str) -> Result<()> {
        let (_, version) = self.task(id).await;
        process_task(
            registry.clone(),
            self.transport.clone(),
            id,
            version,
            "pid",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
    }

    async fn release_acquired(&self, id: &str) {
        let (state, version) = self.task(id).await;
        assert_eq!(state, "acquired");
        task_release(&self.transport, id, version)
            .await
            .expect("release acquired task");
    }

    async fn promise(&self, id: &str) -> DurablePromise {
        self.promises.get(id).await.expect("get promise")
    }

    async fn root_value(&self, id: &str) -> serde_json::Value {
        codec::decode(&self.promise(id).await.value)
            .unwrap()
            .unwrap()
    }
}

async fn seed_interrupted_charge(harness: &Harness, run_id: &str) {
    let reserve_id = format!("{run_id}/0");
    harness
        .promises
        .create(CreateOptions::new(&reserve_id, i64::MAX).tag("workflow:fn", "reserve-seat"))
        .await
        .expect("seed reserve child");
    harness
        .promises
        .resolve(&reserve_id, codec::encode(&"12A").unwrap())
        .await
        .expect("settle reserve child");
    harness
        .promises
        .create(
            CreateOptions::new(format!("{run_id}/1"), i64::MAX).tag("workflow:fn", "charge-card"),
        )
        .await
        .expect("seed interrupted charge child");
}

#[derive(Clone, Debug)]
struct LogRecord {
    target: String,
    message: String,
}

static LOGS: OnceLock<Arc<Mutex<Vec<LogRecord>>>> = OnceLock::new();

fn log_records() -> &'static Arc<Mutex<Vec<LogRecord>>> {
    LOGS.get_or_init(|| Arc::new(Mutex::new(Vec::new())))
}

struct CaptureLayer;

impl<S: Subscriber> Layer<S> for CaptureLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: LayerContext<'_, S>) {
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        log_records().lock().unwrap().push(LogRecord {
            target: event.metadata().target().to_owned(),
            message: visitor.message,
        });
    }
}

#[derive(Default)]
struct MessageVisitor {
    message: String,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        }
    }
}

fn install_log_capture() {
    let subscriber = tracing_subscriber::registry()
        .with(CaptureLayer)
        .with(tracing_subscriber::filter::LevelFilter::DEBUG);
    let _ = tracing::subscriber::set_global_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
}

fn log_count(target: &str, fragment: &str) -> usize {
    log_records()
        .lock()
        .unwrap()
        .iter()
        .filter(|record| record.target == target && record.message.contains(fragment))
        .count()
}

#[tokio::test]
async fn charge_success_completes_the_booking_without_release() {
    let provider = Arc::new(BookingProvider::default());
    let harness = Harness::new();
    let run_id = "booking-success";
    harness
        .start(
            run_id,
            "booking",
            &BookingRequest {
                seat: "12A".to_owned(),
                card: "4242".to_owned(),
            },
        )
        .await;
    let registry = booking_registry(provider.clone(), true);

    harness.run(&registry, run_id).await.expect("run booking");

    assert_eq!(
        harness.root_value(run_id).await,
        json!({
            "status": "booked",
            "seat": "12A",
            "receipt": format!("receipt:{run_id}/charge"),
        })
    );
    assert_eq!(
        provider.calls(),
        vec![
            format!("reserve {run_id}/reserve"),
            format!("charge {run_id}/charge"),
        ]
    );
    assert_eq!(provider.events(), vec!["reserve", "charge"]);
}

#[tokio::test]
async fn rejected_charge_releases_once_after_the_charge_and_cancels() {
    let provider = Arc::new(BookingProvider::default());
    provider.declined.store(true, Ordering::SeqCst);
    let harness = Harness::new();
    let run_id = "booking-declined";
    harness
        .start(
            run_id,
            "booking",
            &BookingRequest {
                seat: "12A".to_owned(),
                card: "4000".to_owned(),
            },
        )
        .await;
    let registry = booking_registry(provider.clone(), true);

    harness.run(&registry, run_id).await.expect("run booking");

    assert_eq!(
        harness.root_value(run_id).await,
        json!({"status": "cancelled", "seat": "12A", "seatReleased": true})
    );
    assert_eq!(
        provider.calls(),
        vec![
            format!("reserve {run_id}/reserve"),
            format!("charge {run_id}/charge"),
            format!("release {run_id}/release"),
        ]
    );
    assert_eq!(provider.events(), vec!["reserve", "charge", "release"]);
    assert!(harness.promise(&format!("{run_id}/1")).await.is_rejected());
    assert!(harness.promise(&format!("{run_id}/2")).await.is_resolved());
}

#[tokio::test]
async fn replacement_replays_a_crash_before_release_without_repeating_earlier_steps() {
    let provider = Arc::new(BookingProvider::default());
    provider.declined.store(true, Ordering::SeqCst);
    let crash = Arc::new(AtomicBool::new(true));
    let release_id = "booking-crash-before-release/2".to_owned();
    let fail_release = {
        let crash = crash.clone();
        move |kind: &str, data: &serde_json::Value| {
            crash.load(Ordering::SeqCst)
                && kind == "promise.create"
                && data.get("id").and_then(|id| id.as_str()) == Some(release_id.as_str())
        }
    };
    let harness = Harness::over(flaky(fail_release));
    let run_id = "booking-crash-before-release";
    harness
        .start(
            run_id,
            "booking",
            &BookingRequest {
                seat: "12A".to_owned(),
                card: "4000".to_owned(),
            },
        )
        .await;

    harness
        .run(&booking_registry(provider.clone(), true), run_id)
        .await
        .expect("first attempt releases the task");

    assert!(harness.promise(run_id).await.is_pending());
    assert!(harness.promise(&format!("{run_id}/1")).await.is_rejected());
    assert!(matches!(
        harness.promises.get(&format!("{run_id}/2")).await,
        Err(ClientError::ServerError { code: 404, .. })
    ));
    assert_eq!(
        provider.calls(),
        vec![
            format!("reserve {run_id}/reserve"),
            format!("charge {run_id}/charge"),
        ]
    );

    crash.store(false, Ordering::SeqCst);
    let replacement = booking_registry(provider.clone(), true);
    harness
        .run(&replacement, run_id)
        .await
        .expect("replacement completes the booking");

    assert_eq!(
        harness.root_value(run_id).await,
        json!({"status": "cancelled", "seat": "12A", "seatReleased": true})
    );
    assert_eq!(
        provider.calls(),
        vec![
            format!("reserve {run_id}/reserve"),
            format!("charge {run_id}/charge"),
            format!("release {run_id}/release"),
        ]
    );
    assert_eq!(provider.events(), vec!["reserve", "charge", "release"]);
}

#[tokio::test]
async fn replacement_does_not_repeat_a_release_that_settled_before_completion() {
    let provider = Arc::new(BookingProvider::default());
    provider.declined.store(true, Ordering::SeqCst);
    let crash = Arc::new(AtomicBool::new(true));
    let root_id = "booking-crash-after-release".to_owned();
    let fail_fulfill = {
        let crash = crash.clone();
        move |kind: &str, data: &serde_json::Value| {
            crash.load(Ordering::SeqCst)
                && kind == "task.fulfill"
                && data.get("id").and_then(|id| id.as_str()) == Some(root_id.as_str())
        }
    };
    let harness = Harness::over(flaky(fail_fulfill));
    let run_id = "booking-crash-after-release";
    harness
        .start(
            run_id,
            "booking",
            &BookingRequest {
                seat: "12A".to_owned(),
                card: "4000".to_owned(),
            },
        )
        .await;

    assert!(
        harness
            .run(&booking_registry(provider.clone(), true), run_id)
            .await
            .is_err(),
        "the lost completion reply leaves the run pending"
    );
    assert!(harness.promise(run_id).await.is_pending());
    assert!(harness.promise(&format!("{run_id}/2")).await.is_resolved());
    assert_eq!(
        provider.calls(),
        vec![
            format!("reserve {run_id}/reserve"),
            format!("charge {run_id}/charge"),
            format!("release {run_id}/release"),
        ]
    );

    harness.release_acquired(run_id).await;
    crash.store(false, Ordering::SeqCst);
    let replacement = booking_registry(provider.clone(), true);
    harness
        .run(&replacement, run_id)
        .await
        .expect("replacement completes the booking");

    assert_eq!(
        harness.root_value(run_id).await,
        json!({"status": "cancelled", "seat": "12A", "seatReleased": true})
    );
    assert_eq!(
        provider.calls(),
        vec![
            format!("reserve {run_id}/reserve"),
            format!("charge {run_id}/charge"),
            format!("release {run_id}/release"),
        ]
    );
    assert_eq!(provider.events(), vec!["reserve", "charge", "release"]);
}

#[tokio::test]
async fn interrupted_charge_reconciles_and_keeps_a_paid_booking() {
    let provider = Arc::new(BookingProvider::default());
    let harness = Harness::new();
    let run_id = "booking-interrupted-charged";
    let charge_key = format!("{run_id}/charge");
    provider.record_charge(&charge_key);
    harness
        .start(
            run_id,
            "booking",
            &BookingRequest {
                seat: "12A".to_owned(),
                card: "4242".to_owned(),
            },
        )
        .await;
    seed_interrupted_charge(&harness, run_id).await;
    let registry = booking_registry(provider.clone(), false);

    harness.run(&registry, run_id).await.expect("run booking");

    assert_eq!(
        harness.root_value(run_id).await,
        json!({"status": "booked", "seat": "12A", "reconciled": true})
    );
    assert_eq!(provider.calls(), vec![format!("reconcile {charge_key}")]);
    assert_eq!(provider.events(), vec!["reconcile"]);
    let interrupted = harness.promise(&format!("{run_id}/1")).await;
    assert!(interrupted.is_rejected());
    assert_eq!(
        interrupted
            .value
            .headers
            .as_ref()
            .and_then(|headers| headers.get("workflow:error"))
            .map(String::as_str),
        Some("interrupted")
    );
}

#[tokio::test]
async fn interrupted_charge_reconciles_and_releases_an_unpaid_booking() {
    let provider = Arc::new(BookingProvider::default());
    let harness = Harness::new();
    let run_id = "booking-interrupted-not-charged";
    let charge_key = format!("{run_id}/charge");
    provider
        .state
        .lock()
        .unwrap()
        .confirmed_absent
        .insert(charge_key.clone());
    harness
        .start(
            run_id,
            "booking",
            &BookingRequest {
                seat: "12A".to_owned(),
                card: "4242".to_owned(),
            },
        )
        .await;
    seed_interrupted_charge(&harness, run_id).await;
    let registry = booking_registry(provider.clone(), false);

    harness.run(&registry, run_id).await.expect("run booking");

    assert_eq!(
        harness.root_value(run_id).await,
        json!({"status": "cancelled", "seat": "12A", "seatReleased": true})
    );
    assert_eq!(
        provider.calls(),
        vec![
            format!("reconcile {charge_key}"),
            format!("release {run_id}/release"),
        ]
    );
    assert_eq!(provider.events(), vec!["reconcile", "release"]);
    assert!(harness.promise(&format!("{run_id}/3")).await.is_resolved());
}

#[tokio::test]
async fn inconclusive_lookup_survives_replacement_without_release_or_recharge() {
    let provider = Arc::new(BookingProvider::default());
    let run_id = "booking-unknown";
    let key = format!("{run_id}/charge");
    let crash = AtomicBool::new(true);
    let harness = Harness::over(flaky(move |kind, data| {
        kind == "task.fulfill" && data["id"] == run_id && crash.swap(false, Ordering::SeqCst)
    }));
    harness
        .start(
            run_id,
            "booking",
            &BookingRequest {
                seat: "12A".into(),
                card: "4242".into(),
            },
        )
        .await;
    seed_interrupted_charge(&harness, run_id).await;
    assert!(harness
        .run(&booking_registry(provider.clone(), false), run_id)
        .await
        .is_err());
    assert!(harness.promise(run_id).await.is_pending());
    assert_eq!(provider.calls(), vec![format!("reconcile {key}")]);
    let lookup = harness.promise(&format!("{run_id}/2")).await;
    assert!(lookup.is_resolved());
    assert_eq!(
        codec::decode::<String>(&lookup.value).unwrap().as_deref(),
        Some("Unknown")
    );

    // Later provider evidence needs a new lookup. Replay must reuse the old one.
    provider.record_charge(&key);
    harness.release_acquired(run_id).await;
    harness
        .run(&booking_registry(provider.clone(), false), run_id)
        .await
        .unwrap();
    assert_eq!(
        harness.root_value(run_id).await,
        json!({"status":"payment_unknown", "seat":"12A", "chargeKey":key})
    );
    assert_eq!(provider.calls(), vec![format!("reconcile {key}")]);
    assert!(matches!(
        harness.promises.get(&format!("{run_id}/3")).await,
        Err(ClientError::ServerError { code: 404, .. })
    ));
}

#[tokio::test]
async fn detached_release_is_not_cleanup() {
    let provider = Arc::new(BookingProvider::default());
    provider.declined.store(true, Ordering::SeqCst);
    let harness = Harness::new();
    let run_id = "booking-detached-cleanup";
    harness
        .start(
            run_id,
            "detached-booking",
            &BookingRequest {
                seat: "12A".to_owned(),
                card: "4000".to_owned(),
            },
        )
        .await;
    let registry = detached_registry(provider.clone());

    harness.run(&registry, run_id).await.expect("run booking");

    assert_eq!(
        harness.root_value(run_id).await,
        json!({"status": "cancelled", "seat": "12A", "seatReleased": false})
    );
    assert!(harness.promise(run_id).await.is_resolved());
    assert!(harness.promise(&format!("{run_id}/2")).await.is_pending());
    assert_eq!(
        provider.calls(),
        vec![
            format!("reserve {run_id}/reserve"),
            format!("charge {run_id}/charge"),
        ]
    );
}

#[tokio::test]
async fn drop_guard_runs_when_the_handler_future_is_dropped_without_recording_cleanup() {
    install_log_capture();
    log_records().lock().unwrap().clear();

    let provider = Arc::new(BookingProvider::default());
    let drops = Arc::new(Mutex::new(Vec::new()));
    let harness = Harness::new();
    let run_id = "booking-drop-guard";
    harness
        .start(
            run_id,
            "drop-booking",
            &BookingRequest {
                seat: "12A".to_owned(),
                card: "4242".to_owned(),
            },
        )
        .await;

    harness
        .run(&drop_registry(provider.clone(), drops.clone()), run_id)
        .await
        .expect("first attempt suspends");

    assert!(harness.promise(run_id).await.is_pending());
    assert_eq!(*drops.lock().unwrap(), vec!["cleanup-guard"]);
    assert_eq!(log_count("booking-drop-probe", "cleanup guard dropped"), 1);
    assert!(matches!(
        harness.promises.get(&format!("{run_id}/1")).await,
        Err(ClientError::ServerError { code: 404, .. })
    ));
    assert_eq!(provider.calls(), vec![format!("reserve {run_id}/reserve")]);

    let approval = format!("{run_id}/approval");
    harness
        .promises
        .resolve(&approval, codec::encode(&true).unwrap())
        .await
        .expect("settle approval");
    let replacement = drop_registry(provider.clone(), drops.clone());
    harness
        .run(&replacement, run_id)
        .await
        .expect("replacement completes");

    assert!(harness.promise(run_id).await.is_resolved());
    assert_eq!(
        *drops.lock().unwrap(),
        vec!["cleanup-guard", "cleanup-guard"]
    );
    assert_eq!(log_count("booking-drop-probe", "cleanup guard dropped"), 2);
    assert!(matches!(
        harness.promises.get(&format!("{run_id}/1")).await,
        Err(ClientError::ServerError { code: 404, .. })
    ));
    assert_eq!(provider.calls(), vec![format!("reserve {run_id}/reserve")]);
    let sdk_drop_logs = log_records()
        .lock()
        .unwrap()
        .iter()
        .filter(|record| {
            record.target.starts_with("durable_nats_sdk")
                && record.message.to_lowercase().contains("drop")
        })
        .count();
    assert_eq!(sdk_drop_logs, 0, "the SDK logs nothing about a Drop guard");
}

#[test]
fn guide_shows_the_tested_workflow_after_interrupted_effects() {
    let guide = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/workflows.md"))
        .expect("read workflows guide");
    let interrupted = guide.find("## Interrupted effects").expect("section");
    let undoing = guide
        .find("## Undoing completed steps")
        .expect("undoing section");
    let failure_modes = guide
        .find("## Failure modes and replay")
        .expect("failure modes section");
    assert!(interrupted < undoing);
    assert!(undoing < failure_modes);
    let section = &guide[undoing..failure_modes];
    let documented = section
        .split("```rust")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("workflow code block")
        .trim();

    let source = include_str!("booking_compensation_test.rs");
    let start_marker = "\n// booking-workflow:start\n";
    let end_marker = "\n// booking-workflow:end\n";
    let start = source.find(start_marker).expect("start marker") + start_marker.len();
    let end = source.find(end_marker).expect("end marker");
    assert_eq!(documented, source[start..end].trim());
}

#[test]
fn sdk_has_no_compensation_terminal_or_handoff_api() {
    let sources = [
        include_str!("../src/client.rs"),
        include_str!("../src/context.rs"),
        include_str!("../src/error.rs"),
        include_str!("../src/events.rs"),
        include_str!("../src/worker.rs"),
    ];
    for source in sources {
        for name in [
            "pub fn compensate",
            "pub fn escalate",
            "pub fn handoff",
            "Compensated",
        ] {
            assert!(
                !source.contains(name),
                "unexpected compensation API: {name}"
            );
        }
    }
}
