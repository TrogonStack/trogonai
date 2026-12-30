#![allow(clippy::expect_used, clippy::unwrap_used)]

mod retained_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_nats::jetstream::stream::{Config, DiscardPolicy, StorageType};
use trogon_key_custody::session_generation::{
    SEALING_DATA_KEYS_BUCKET, SessionGenerationCustody as SessionGenerationCustodyPort, SessionGenerationRegistry,
};
use trogon_key_management::test_support::InMemoryKeyManagement;
use trogon_key_management::{
    AuthenticatedBinding, Dek, KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability,
    KeyOperationError, KeyPurpose, KeyRef, KeyState, KeyUseDenialReason, TenantId, UnwrapDek, WrapDek, WrappedDek,
};
use trogon_nats::test_support::TlsJetStreamCluster;
use trogon_nats::{NatsToken, connect_once};
use trogon_sealing::SeriesId;
use zeroize::Zeroizing;

use super::*;
use crate::broker_token_envelope::{
    CurrentKeyError, CurrentTokenSetKey, HistoricalKey, KeyCustodyTokenSetKeySeries, TenantKeyTier, TenantKeyTierError,
    TenantKeyTierSource, TokenSetKeyHistory,
};
use crate::session_generation_custody::SessionGenerationCustody;
use crate::session_lease_issuer::SessionLeaseBackendReconciliation;

const ACCOUNT: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const STREAM: &str = "SESSION_EVENTS";
const WAIT: Duration = Duration::from_secs(5);

fn tenant() -> TenantId {
    TenantId::new(ACCOUNT).expect("tenant")
}

fn series() -> SeriesId {
    format!("{ACCOUNT}.{STREAM}").parse().expect("series")
}

fn purpose() -> KeyPurpose {
    KeyPurpose::new("sealing").expect("purpose")
}

fn key(name: &str) -> KeyRef {
    KeyRef::new(name).expect("key ref")
}

fn historical(generation: u32, key_ref: &KeyRef) -> HistoricalKey {
    HistoricalKey {
        generation: NonZeroU32::new(generation).expect("generation"),
        key_ref: key_ref.clone(),
    }
}

fn key_binding(key_ref: &KeyRef, state: KeyState) -> KeyBinding {
    KeyBinding::new(
        key_ref.clone(),
        tenant(),
        purpose(),
        state,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
        vec![KeyCapability::EnvelopeWrapping],
    )
}

#[derive(Clone, Default)]
struct FakeHistory {
    entries: Arc<Mutex<Vec<HistoricalKey>>>,
}

impl FakeHistory {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<HistoricalKey>> {
        self.entries.lock().expect("history lock")
    }
}

impl TokenSetKeyHistory for FakeHistory {
    type Error = Infallible;

    async fn entries(&self, _tenant: &TenantId, _purpose: &KeyPurpose) -> Result<Vec<HistoricalKey>, Self::Error> {
        Ok(self.entries.lock().expect("history lock").clone())
    }
}

#[derive(Clone, Default)]
struct FakeCurrent {
    entries: Arc<Mutex<Vec<HistoricalKey>>>,
}

impl CurrentTokenSetKey for FakeCurrent {
    async fn current_key(&self, _tenant: &TenantId, _purpose: &KeyPurpose) -> Result<Option<KeyRef>, CurrentKeyError> {
        Ok(self
            .entries
            .lock()
            .expect("current lock")
            .last()
            .map(|entry| entry.key_ref.clone()))
    }
}

#[derive(Clone, Default)]
struct FakeTiers {
    tiers: Arc<Mutex<BTreeMap<String, TenantKeyTier>>>,
}

impl FakeTiers {
    fn insert(&self, key: &KeyRef, tier: TenantKeyTier) {
        self.tiers
            .lock()
            .expect("tier lock")
            .insert(key.as_str().to_owned(), tier);
    }
}

impl TenantKeyTierSource for FakeTiers {
    async fn tier(&self, key: &KeyRef) -> Result<TenantKeyTier, TenantKeyTierError> {
        self.tiers
            .lock()
            .expect("tier lock")
            .get(key.as_str())
            .copied()
            .ok_or(TenantKeyTierError::UnknownKey)
    }
}

#[derive(Clone, Default)]
struct FixtureAdmission {
    bindings: Arc<Mutex<BTreeMap<String, KeyBinding>>>,
    paused: Arc<Mutex<BTreeSet<String>>>,
}

impl FixtureAdmission {
    fn insert(&self, binding: KeyBinding) {
        self.bindings
            .lock()
            .expect("binding lock")
            .insert(binding.key_ref().as_str().to_owned(), binding);
    }

    fn pause(&self, key: &KeyRef) {
        self.paused.lock().expect("pause lock").insert(key.as_str().to_owned());
    }
}

impl KeyAdmissionView for FixtureAdmission {
    async fn binding(&self, key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        let binding = self
            .bindings
            .lock()
            .expect("binding lock")
            .get(key.as_str())
            .cloned()
            .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))?;
        if self.paused.lock().expect("pause lock").contains(key.as_str()) {
            return Ok(KeyBinding::new(
                binding.key_ref().clone(),
                binding.tenant().clone(),
                binding.purpose().clone(),
                binding.state(),
                KeyAdmission::Paused,
                binding.lifecycle(),
                binding.capabilities().to_vec(),
            ));
        }
        Ok(binding)
    }
}

#[derive(Clone)]
struct SharedKms(Arc<InMemoryKeyManagement>);

impl WrapDek for SharedKms {
    type Error = KeyOperationError;

    async fn wrap_dek(
        &self,
        key: &KeyRef,
        dek: Dek,
        binding: &AuthenticatedBinding,
    ) -> Result<WrappedDek, Self::Error> {
        self.0.wrap_dek(key, dek, binding).await
    }
}

impl UnwrapDek for SharedKms {
    type Error = KeyOperationError;

    async fn unwrap_dek(
        &self,
        key: &KeyRef,
        wrapped: &WrappedDek,
        binding: &AuthenticatedBinding,
    ) -> Result<Dek, Self::Error> {
        self.0.unwrap_dek(key, wrapped, binding).await
    }
}

#[derive(Clone)]
struct CountingKms {
    inner: SharedKms,
    unwraps: Arc<AtomicUsize>,
}

impl WrapDek for CountingKms {
    type Error = KeyOperationError;

    async fn wrap_dek(
        &self,
        key: &KeyRef,
        dek: Dek,
        binding: &AuthenticatedBinding,
    ) -> Result<WrappedDek, Self::Error> {
        self.inner.wrap_dek(key, dek, binding).await
    }
}

impl UnwrapDek for CountingKms {
    type Error = KeyOperationError;

    async fn unwrap_dek(
        &self,
        key: &KeyRef,
        wrapped: &WrappedDek,
        binding: &AuthenticatedBinding,
    ) -> Result<Dek, Self::Error> {
        self.unwraps.fetch_add(1, Ordering::SeqCst);
        self.inner.unwrap_dek(key, wrapped, binding).await
    }
}

#[derive(Clone)]
struct SlowKms {
    inner: SharedKms,
    delay: Duration,
}

impl WrapDek for SlowKms {
    type Error = KeyOperationError;

    async fn wrap_dek(
        &self,
        key: &KeyRef,
        dek: Dek,
        binding: &AuthenticatedBinding,
    ) -> Result<WrappedDek, Self::Error> {
        self.inner.wrap_dek(key, dek, binding).await
    }
}

impl UnwrapDek for SlowKms {
    type Error = KeyOperationError;

    async fn unwrap_dek(
        &self,
        key: &KeyRef,
        wrapped: &WrappedDek,
        binding: &AuthenticatedBinding,
    ) -> Result<Dek, Self::Error> {
        tokio::time::sleep(self.delay).await;
        self.inner.unwrap_dek(key, wrapped, binding).await
    }
}

type TestKeys = KeyCustodyTokenSetKeySeries<FakeCurrent, FakeHistory, FakeTiers, FixtureAdmission>;

struct Fixture<M> {
    custody: SessionGenerationCustody<TestKeys, M>,
    history: FakeHistory,
    tiers: FakeTiers,
    admission: FixtureAdmission,
    kms: SharedKms,
}

fn shared_kms() -> SharedKms {
    SharedKms(Arc::new(InMemoryKeyManagement::default()))
}

fn fixture_with_kms<M>(kms: M) -> Fixture<M>
where
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Clone + Send + Sync + 'static,
{
    let entries = Arc::new(Mutex::new(Vec::new()));
    let current = FakeCurrent {
        entries: Arc::clone(&entries),
    };
    let history = FakeHistory {
        entries: Arc::clone(&entries),
    };
    let tiers = FakeTiers::default();
    let admission = FixtureAdmission::default();
    let keys = KeyCustodyTokenSetKeySeries::new(current, history.clone(), tiers.clone(), admission.clone());
    let custody = SessionGenerationCustody::new_for_test(keys, kms, tenant(), series()).expect("custody");
    Fixture {
        custody,
        history,
        tiers,
        admission,
        kms: shared_kms(),
    }
}

fn fixture() -> Fixture<SharedKms> {
    let kms = shared_kms();
    let mut fixture = fixture_with_kms(kms.clone());
    fixture.kms = kms;
    fixture
}

fn install_platform(fixture: &Fixture<impl Clone>) -> KeyRef {
    let platform = key("platform-key");
    fixture.history.lock().push(historical(1, &platform));
    fixture.tiers.insert(&platform, TenantKeyTier::Platform);
    fixture.admission.insert(key_binding(&platform, KeyState::Active));
    fixture
        .kms
        .0
        .install_key(platform.clone(), tenant(), purpose(), Zeroizing::new([9u8; 32]))
        .expect("install platform");
    platform
}

fn add_customer(fixture: &Fixture<impl Clone>) -> KeyRef {
    let customer = key("customer-key");
    fixture.history.lock().push(historical(2, &customer));
    fixture.tiers.insert(&customer, TenantKeyTier::CustomerManaged);
    fixture.admission.insert(key_binding(&customer, KeyState::Active));
    fixture
        .kms
        .0
        .install_key(customer.clone(), tenant(), purpose(), Zeroizing::new([7u8; 32]))
        .expect("install customer");
    customer
}

fn durable_stream_config() -> Config {
    Config {
        name: format!("KV_{SEALING_DATA_KEYS_BUCKET}"),
        subjects: vec![format!("$KV.{SEALING_DATA_KEYS_BUCKET}.>")],
        storage: StorageType::File,
        discard: DiscardPolicy::New,
        max_messages_per_subject: 1,
        deny_delete: true,
        deny_purge: true,
        num_replicas: 3,
        ..Default::default()
    }
}

async fn live_registry() -> (SessionGenerationRegistry, TlsJetStreamCluster) {
    let issuer = NatsToken::new("session-backend").expect("issuer");
    let cluster = TlsJetStreamCluster::start(&[(
        issuer.clone(),
        serde_json::json!({
            "publish": [
                "$JS.API.STREAM.CREATE.KV_SEALING_DATA_KEYS",
                "$JS.API.STREAM.INFO.KV_SEALING_DATA_KEYS",
                "$JS.API.STREAM.MSG.GET.KV_SEALING_DATA_KEYS",
                format!("$KV.SEALING_DATA_KEYS.{ACCOUNT}.{STREAM}")
            ],
            "subscribe": ["_INBOX.>"]
        }),
    )])
    .await;
    let config = cluster.config(&issuer).expect("issuer config");
    let client = connect_once(&config, config.auth.clone(), WAIT).await.expect("connect");
    let context = async_nats::jetstream::new(client);
    context
        .create_stream(durable_stream_config())
        .await
        .expect("create sealing registry");
    let registry = SessionGenerationRegistry::bind(context).await.expect("bind registry");
    (registry, cluster)
}

#[tokio::test]
async fn schedule_refuses_zero_or_over_issuer_unwrap_floor() {
    let fixture = fixture();
    let (registry, _cluster) = live_registry().await;
    let backend = SessionLeaseBackend::empty_history(fixture.custody, registry);
    assert!(matches!(
        backend.clone().with_schedule(Duration::ZERO, Duration::from_millis(10)),
        Err(SessionLeaseBackendError::Schedule)
    ));
    assert!(matches!(
        backend.clone().with_schedule(Duration::from_millis(10), Duration::ZERO),
        Err(SessionLeaseBackendError::Schedule)
    ));
    assert!(matches!(
        backend.with_schedule(Duration::from_secs(55), Duration::from_millis(10)),
        Err(SessionLeaseBackendError::Schedule)
    ));
}

#[tokio::test]
async fn reconcile_proves_the_exact_current_generation_and_keeps_readiness() {
    let (registry, _cluster) = live_registry().await;
    let fixture = fixture();
    let platform = install_platform(&fixture);
    fixture.custody.initialize(&registry).await.expect("initialize");
    let current = registry.current(&series()).await.expect("current");
    assert_eq!(current.wraps().as_slice()[0].kek_ref().as_str(), platform.as_str());

    let backend = SessionLeaseBackend::empty_history(fixture.custody.clone(), registry.clone())
        .with_schedule(Duration::from_millis(40), Duration::from_millis(500))
        .expect("schedule");
    let ready = SessionLeaseBackendReconciliation::reconcile(&backend, &current)
        .await
        .expect("reconcile must unwrap the live generation");
    assert!(matches!(ready.has_changed(), Ok(false)));

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        matches!(ready.has_changed(), Ok(false)),
        "stable readiness must not withdraw while the pin still unwraps"
    );
    let confirmed = registry.current(&series()).await.expect("confirmed");
    assert_eq!(confirmed.key_ref(), current.key_ref());
    assert_eq!(confirmed.wraps(), current.wraps());
    SessionGenerationCustodyPort::verify(&fixture.custody, confirmed.key_ref(), confirmed.wraps())
        .await
        .expect("pin still opens");
}

#[tokio::test]
async fn reconcile_refuses_a_stale_pin_that_is_not_the_registry_head() {
    let (registry, _cluster) = live_registry().await;
    let fixture = fixture();
    install_platform(&fixture);
    fixture.custody.initialize(&registry).await.expect("initialize");
    let pinned = registry.current(&series()).await.expect("current");

    add_customer(&fixture);
    let rotated = fixture
        .custody
        .lease_for_seal(&registry, trogon_sealing::SealingUnits::new(1).unwrap())
        .await
        .expect("rotate");
    assert_ne!(rotated.key_ref(), pinned.key_ref());

    let backend = SessionLeaseBackend::empty_history(fixture.custody, registry)
        .with_schedule(Duration::from_millis(40), Duration::from_millis(500))
        .expect("schedule");
    assert!(matches!(
        SessionLeaseBackendReconciliation::reconcile(&backend, &pinned).await,
        Err(SessionLeaseBackendError::Rotated)
    ));
}

#[tokio::test]
async fn key_set_change_withdraws_retained_readiness() {
    let (registry, _cluster) = live_registry().await;
    let fixture = fixture();
    install_platform(&fixture);
    fixture.custody.initialize(&registry).await.expect("initialize");
    let current = registry.current(&series()).await.expect("current");

    let backend = SessionLeaseBackend::empty_history(fixture.custody.clone(), registry)
        .with_schedule(Duration::from_millis(40), Duration::from_millis(500))
        .expect("schedule");
    let mut ready = SessionLeaseBackendReconciliation::reconcile(&backend, &current)
        .await
        .expect("reconcile");

    add_customer(&fixture);
    tokio::time::timeout(WAIT, ready.changed())
        .await
        .expect("backend must withdraw after the ordered key set changes")
        .expect("sender must signal withdrawal");
}

#[tokio::test]
async fn paused_key_withdraws_retained_readiness() {
    let (registry, _cluster) = live_registry().await;
    let fixture = fixture();
    let platform = install_platform(&fixture);
    fixture.custody.initialize(&registry).await.expect("initialize");
    let current = registry.current(&series()).await.expect("current");

    let backend = SessionLeaseBackend::empty_history(fixture.custody, registry)
        .with_schedule(Duration::from_millis(40), Duration::from_millis(500))
        .expect("schedule");
    let mut ready = SessionLeaseBackendReconciliation::reconcile(&backend, &current)
        .await
        .expect("reconcile");

    fixture.admission.pause(&platform);
    tokio::time::timeout(WAIT, ready.changed())
        .await
        .expect("backend must withdraw when custody can no longer unwrap")
        .expect("sender must signal withdrawal");
}

#[tokio::test]
async fn generation_rotation_withdraws_retained_readiness() {
    let (registry, _cluster) = live_registry().await;
    let fixture = fixture();
    install_platform(&fixture);
    fixture.custody.initialize(&registry).await.expect("initialize");
    let current = registry.current(&series()).await.expect("current");

    let backend = SessionLeaseBackend::empty_history(fixture.custody.clone(), registry.clone())
        .with_schedule(Duration::from_millis(40), Duration::from_millis(500))
        .expect("schedule");
    let mut ready = SessionLeaseBackendReconciliation::reconcile(&backend, &current)
        .await
        .expect("reconcile");

    add_customer(&fixture);
    let rotated = fixture
        .custody
        .lease_for_seal(&registry, trogon_sealing::SealingUnits::new(1).unwrap())
        .await
        .expect("rotate");
    assert_ne!(rotated.key_ref(), current.key_ref());

    tokio::time::timeout(WAIT, ready.changed())
        .await
        .expect("backend must withdraw after registry rotation")
        .expect("sender must signal withdrawal");
}

#[tokio::test]
async fn slow_backend_proof_times_out_closed() {
    let (registry, _cluster) = live_registry().await;
    let shared = shared_kms();
    // Initialize under a fast KMS, then swap the slow unwrap path into custody.
    let mut fixture = fixture_with_kms(shared.clone());
    fixture.kms = shared.clone();
    install_platform(&fixture);
    fixture.custody.initialize(&registry).await.expect("initialize");
    let current = registry.current(&series()).await.expect("current");

    let keys = KeyCustodyTokenSetKeySeries::new(
        FakeCurrent {
            entries: Arc::clone(&fixture.history.entries),
        },
        fixture.history.clone(),
        fixture.tiers.clone(),
        fixture.admission.clone(),
    );
    let slow_custody = SessionGenerationCustody::new_for_test(
        keys,
        SlowKms {
            inner: shared,
            delay: Duration::from_secs(2),
        },
        tenant(),
        series(),
    )
    .expect("slow custody");
    let backend = SessionLeaseBackend::empty_history(slow_custody, registry)
        .with_schedule(Duration::from_millis(40), Duration::from_millis(50))
        .expect("schedule");
    assert!(matches!(
        SessionLeaseBackendReconciliation::reconcile(&backend, &current).await,
        Err(SessionLeaseBackendError::Timeout)
    ));
}

#[tokio::test]
async fn dropping_the_receiver_stops_repeated_reconciliation() {
    let (registry, _cluster) = live_registry().await;
    let shared = shared_kms();
    let unwraps = Arc::new(AtomicUsize::new(0));
    let counting = CountingKms {
        inner: shared.clone(),
        unwraps: Arc::clone(&unwraps),
    };
    let mut fixture = fixture_with_kms(counting);
    fixture.kms = shared;
    install_platform(&fixture);
    fixture.custody.initialize(&registry).await.expect("initialize");
    let current = registry.current(&series()).await.expect("current");

    let backend = SessionLeaseBackend::empty_history(fixture.custody, registry)
        .with_schedule(Duration::from_millis(30), Duration::from_millis(500))
        .expect("schedule");
    let ready = SessionLeaseBackendReconciliation::reconcile(&backend, &current)
        .await
        .expect("reconcile");
    assert!(unwraps.load(Ordering::SeqCst) >= 1);

    drop(ready);
    let after_drop = unwraps.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        unwraps.load(Ordering::SeqCst),
        after_drop,
        "monitor must stop promptly once every readiness receiver is gone"
    );
}
