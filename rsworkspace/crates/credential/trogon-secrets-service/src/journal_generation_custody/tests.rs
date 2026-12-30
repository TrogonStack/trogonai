mod issuer_tests;
mod transport_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_nats::jetstream::stream::{Config, DiscardPolicy, StorageType};
use trogon_key_custody::journal_generation::{
    JournalGenerationCustody as JournalGenerationCustodyPort, JournalGenerationRegistry, JournalStore,
    PROVIDER_PRIMARY_COMPLETIONS_STREAM, PROVIDER_SENDER_RECOVERIES_STREAM, SEALING_DATA_KEYS_BUCKET,
};
use trogon_key_management::test_support::InMemoryKeyManagement;
use trogon_key_management::{
    AuthenticatedBinding, Dek, KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability,
    KeyOperationError, KeyPurpose, KeyRef, KeyState, KeyUseDenialReason, TenantId, UnwrapDek, WrapDek, WrappedDek,
};
use trogon_nats::test_support::TlsJetStreamCluster;
use trogon_nats::{NatsToken, connect_once};
use trogon_sealing::{DataKeyRef, Generation, KeyManagementSealing, SealingUnits, SeriesId, ShareWrap, ShareWraps};
use zeroize::Zeroizing;

use crate::broker_token_envelope::{
    CurrentKeyError, CurrentTokenSetKey, HistoricalKey, KeyCustodyTokenSetKeySeries, TenantKeyTier, TenantKeyTierError,
    TenantKeyTierSource, TokenSetKeyHistory,
};

use super::{JournalGenerationCustody, JournalGenerationCustodyError};

const ACCOUNT: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const JOURNAL: JournalStore = JournalStore::PrimaryCompletions;
const STREAM: &str = PROVIDER_PRIMARY_COMPLETIONS_STREAM;

fn tenant() -> TenantId {
    TenantId::new(ACCOUNT).expect("tenant")
}

fn series() -> SeriesId {
    format!("{ACCOUNT}.{STREAM}").parse().expect("series")
}

fn sibling_series() -> SeriesId {
    format!("{ACCOUNT}.{PROVIDER_SENDER_RECOVERIES_STREAM}")
        .parse()
        .expect("sibling series")
}

fn purpose() -> KeyPurpose {
    KeyPurpose::new("sealing").expect("purpose")
}

fn key(name: &str) -> KeyRef {
    KeyRef::new(name).expect("key ref")
}

fn units(n: u64) -> SealingUnits {
    SealingUnits::new(n).expect("units")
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
    authorizations: Arc<AtomicUsize>,
}

impl FakeCurrent {
    fn authorize_count(&self) -> usize {
        self.authorizations.load(Ordering::SeqCst)
    }
}

impl CurrentTokenSetKey for FakeCurrent {
    async fn current_key(&self, _tenant: &TenantId, _purpose: &KeyPurpose) -> Result<Option<KeyRef>, CurrentKeyError> {
        self.authorizations.fetch_add(1, Ordering::SeqCst);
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

type TestKeys = KeyCustodyTokenSetKeySeries<FakeCurrent, FakeHistory, FakeTiers, FixtureAdmission>;
type TestCustody = JournalGenerationCustody<TestKeys, SharedKms>;

struct Fixture {
    custody: TestCustody,
    current: FakeCurrent,
    history: FakeHistory,
    tiers: FakeTiers,
    admission: FixtureAdmission,
    kms: SharedKms,
}

fn fixture() -> Fixture {
    let entries = Arc::new(Mutex::new(Vec::new()));
    let current = FakeCurrent {
        entries: Arc::clone(&entries),
        authorizations: Arc::new(AtomicUsize::new(0)),
    };
    let history = FakeHistory {
        entries: Arc::clone(&entries),
    };
    let tiers = FakeTiers::default();
    let admission = FixtureAdmission::default();
    let keys = KeyCustodyTokenSetKeySeries::new(current.clone(), history.clone(), tiers.clone(), admission.clone());
    let kms = SharedKms(Arc::new(InMemoryKeyManagement::default()));
    let custody =
        JournalGenerationCustody::new_for_test(keys, kms.clone(), tenant(), series(), JOURNAL).expect("custody");
    Fixture {
        custody,
        current,
        history,
        tiers,
        admission,
        kms,
    }
}

fn install_platform(fixture: &Fixture) -> KeyRef {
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

fn install_customer_managed(fixture: &Fixture) -> (KeyRef, KeyRef) {
    (install_platform(fixture), add_customer(fixture))
}

fn add_customer(fixture: &Fixture) -> KeyRef {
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

fn key_ref(generation: u32) -> DataKeyRef {
    DataKeyRef::new(series(), Generation::new(generation).expect("generation"))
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

#[test]
fn construction_requires_exact_boot_pinned_journal_series() {
    let fixture = fixture();
    let keys = KeyCustodyTokenSetKeySeries::new(
        fixture.current.clone(),
        fixture.history.clone(),
        fixture.tiers.clone(),
        fixture.admission.clone(),
    );
    let wrong_stream = format!("{ACCOUNT}.SESSION_EVENTS").parse().expect("series");
    assert!(matches!(
        JournalGenerationCustody::new_for_test(keys.clone(), fixture.kms.clone(), tenant(), wrong_stream, JOURNAL),
        Err(JournalGenerationCustodyError::Series)
    ));
    assert!(matches!(
        JournalGenerationCustody::new_for_test(keys.clone(), fixture.kms.clone(), tenant(), sibling_series(), JOURNAL),
        Err(JournalGenerationCustodyError::Series)
    ));
    let malformed = "A".repeat(55) + "B";
    assert!(matches!(
        JournalGenerationCustody::new_for_test(
            keys.clone(),
            fixture.kms.clone(),
            TenantId::new(&malformed).unwrap(),
            format!("{malformed}.{STREAM}").parse().unwrap(),
            JOURNAL
        ),
        Err(JournalGenerationCustodyError::Series)
    ));
    let other_tenant = TenantId::new(nkeys::KeyPair::new_account().public_key()).expect("tenant");
    assert!(matches!(
        JournalGenerationCustody::new_for_test(keys, fixture.kms, other_tenant, series(), JOURNAL),
        Err(JournalGenerationCustodyError::Series)
    ));
    assert_eq!(fixture.custody.journal(), JOURNAL);
}

#[tokio::test]
async fn prepare_requires_exact_ordered_live_keys_including_customer() {
    let fixture = fixture();
    let (platform, customer) = install_customer_managed(&fixture);
    let wraps = JournalGenerationCustodyPort::prepare(&fixture.custody, &key_ref(1))
        .await
        .expect("prepare");
    assert_eq!(wraps.as_slice().len(), 2);
    assert_eq!(wraps.as_slice()[0].kek_ref().as_str(), platform.as_str());
    assert_eq!(wraps.as_slice()[1].kek_ref().as_str(), customer.as_str());
}

#[tokio::test]
async fn key_authority_denies_a_paused_current_key_on_seal() {
    let fixture = fixture();
    let platform = install_platform(&fixture);
    fixture.admission.pause(&platform);
    assert!(matches!(
        JournalGenerationCustodyPort::prepare(&fixture.custody, &key_ref(1)).await,
        Err(JournalGenerationCustodyError::Denied)
    ));
}

#[tokio::test]
async fn historical_open_stays_independent_of_the_current_default() {
    let fixture = fixture();
    let (platform, customer) = install_customer_managed(&fixture);
    let wraps = JournalGenerationCustodyPort::prepare(&fixture.custody, &key_ref(3))
        .await
        .expect("prepare");
    JournalGenerationCustodyPort::verify(&fixture.custody, &key_ref(3), &wraps)
        .await
        .expect("verify original keys");

    let rotated = key("rotated-customer");
    fixture.history.lock().push(historical(3, &rotated));
    fixture.tiers.insert(&rotated, TenantKeyTier::CustomerManaged);
    fixture.admission.insert(key_binding(&rotated, KeyState::Active));
    fixture
        .kms
        .0
        .install_key(rotated.clone(), tenant(), purpose(), Zeroizing::new([5u8; 32]))
        .expect("install rotated");

    let opened = fixture
        .custody
        .open_stored(&key_ref(3), &wraps)
        .await
        .expect("historical open");
    assert_eq!(opened.key_ref(), &key_ref(3));
    assert_eq!(opened.wraps.as_slice()[0].kek_ref().as_str(), platform.as_str());
    assert_eq!(opened.wraps.as_slice()[1].kek_ref().as_str(), customer.as_str());
}

#[tokio::test]
async fn substitution_of_wrap_order_or_key_is_denied() {
    let fixture = fixture();
    install_customer_managed(&fixture);
    let wraps = JournalGenerationCustodyPort::prepare(&fixture.custody, &key_ref(1))
        .await
        .expect("prepare");

    let reordered = ShareWraps::new(vec![
        ShareWrap::new(
            wraps.as_slice()[1].kek_ref().clone(),
            wraps.as_slice()[1].wrapping_algorithm(),
            wraps.as_slice()[1].wrapped_dek().clone(),
        ),
        ShareWrap::new(
            wraps.as_slice()[0].kek_ref().clone(),
            wraps.as_slice()[0].wrapping_algorithm(),
            wraps.as_slice()[0].wrapped_dek().clone(),
        ),
    ])
    .expect("reordered wraps");
    assert!(matches!(
        JournalGenerationCustodyPort::verify(&fixture.custody, &key_ref(1), &reordered).await,
        Err(JournalGenerationCustodyError::Denied | JournalGenerationCustodyError::Invalid)
    ));

    let foreign = ShareWraps::new(vec![
        ShareWrap::new(
            wraps.as_slice()[0].kek_ref().clone(),
            wraps.as_slice()[0].wrapping_algorithm(),
            wraps.as_slice()[0].wrapped_dek().clone(),
        ),
        ShareWrap::new(
            trogon_sealing::KekRef::new("foreign-key").expect("kek"),
            wraps.as_slice()[1].wrapping_algorithm(),
            wraps.as_slice()[1].wrapped_dek().clone(),
        ),
    ])
    .expect("foreign wraps");
    assert!(matches!(
        JournalGenerationCustodyPort::verify(&fixture.custody, &key_ref(1), &foreign).await,
        Err(JournalGenerationCustodyError::Denied | JournalGenerationCustodyError::Invalid)
    ));
}

#[tokio::test]
async fn a_tier_upgrade_requires_the_customer_wrap_for_new_seals_only() {
    let fixture = fixture();
    install_platform(&fixture);
    let wraps = JournalGenerationCustodyPort::prepare(&fixture.custody, &key_ref(1))
        .await
        .unwrap();
    let before = fixture.current.authorize_count();
    add_customer(&fixture);
    assert!(matches!(
        JournalGenerationCustodyPort::verify(&fixture.custody, &key_ref(1), &wraps).await,
        Err(JournalGenerationCustodyError::Denied)
    ));
    assert!(fixture.current.authorize_count() > before);
    let after = fixture.current.authorize_count();
    fixture.custody.open_stored(&key_ref(1), &wraps).await.unwrap();
    assert_eq!(fixture.current.authorize_count(), after);
}

#[tokio::test]
async fn kms_seal_path_cannot_bypass_registry_debit() {
    let fixture = fixture();
    install_platform(&fixture);
    let sealing = KeyManagementSealing::new(
        super::TrustedJournalKeys {
            keys: KeyCustodyTokenSetKeySeries::new(
                fixture.current.clone(),
                fixture.history.clone(),
                fixture.tiers.clone(),
                fixture.admission.clone(),
            ),
            tenant: tenant(),
            series: series(),
        },
        fixture.kms.clone(),
    );
    assert!(matches!(
        trogon_sealing::LeaseForSeal::lease_for_seal(&sealing, &series(), units(1)).await,
        Err(trogon_sealing::KeyManagementSealingError::Selection(
            JournalGenerationCustodyError::Denied
        ))
    ));
}

#[tokio::test]
async fn lease_for_seal_requires_one_unit_and_matching_registry_store() {
    let issuer = NatsToken::new("journal-seal-issuer").expect("issuer");
    let cluster = TlsJetStreamCluster::start(&[(
        issuer.clone(),
        serde_json::json!({
            "publish": [
                "$JS.API.STREAM.CREATE.KV_SEALING_DATA_KEYS",
                "$JS.API.STREAM.INFO.KV_SEALING_DATA_KEYS",
                "$JS.API.STREAM.MSG.GET.KV_SEALING_DATA_KEYS",
                format!("$KV.SEALING_DATA_KEYS.{ACCOUNT}.{STREAM}"),
                format!("$KV.SEALING_DATA_KEYS.{ACCOUNT}.{PROVIDER_SENDER_RECOVERIES_STREAM}")
            ],
            "subscribe": ["_INBOX.>"]
        }),
    )])
    .await;
    let config = cluster.config(&issuer).expect("issuer config");
    let client = connect_once(&config, config.auth.clone(), Duration::from_secs(5))
        .await
        .expect("connect");
    let context = async_nats::jetstream::new(client);
    context
        .create_stream(durable_stream_config())
        .await
        .expect("create sealing registry");
    let primary = JournalGenerationRegistry::bind(context.clone(), JournalStore::PrimaryCompletions)
        .await
        .expect("bind primary");
    let recoveries = JournalGenerationRegistry::bind(context, JournalStore::SenderRecoveries)
        .await
        .expect("bind recoveries");

    let fixture = fixture();
    install_platform(&fixture);
    fixture.custody.initialize(&primary).await.expect("initialize");

    assert!(matches!(
        fixture.custody.lease_for_seal(&primary, units(2)).await,
        Err(JournalGenerationCustodyError::Units)
    ));
    assert!(matches!(
        fixture.custody.initialize(&recoveries).await,
        Err(JournalGenerationCustodyError::Series)
    ));
    assert!(matches!(
        fixture.custody.lease_for_seal(&recoveries, units(1)).await,
        Err(JournalGenerationCustodyError::Series)
    ));

    let first = fixture
        .custody
        .lease_for_seal(&primary, units(1))
        .await
        .expect("first lease");
    let after_first = primary.current(&series()).await.expect("current");
    assert_eq!(after_first.reserved(), units(1));
    assert_eq!(first.key_ref().generation().get(), 1);
    assert_eq!(&first.wraps, after_first.wraps());

    let opened = fixture
        .custody
        .lease_for_open(&primary, first.key_ref(), &first.wraps)
        .await
        .unwrap();
    assert!(first.data_key.expose_secret() == opened.data_key.expose_secret());

    let customer = add_customer(&fixture);
    let rotated = fixture.custody.lease_for_seal(&primary, units(1)).await.unwrap();
    assert_eq!(rotated.generation().get(), 2);
    assert_eq!(rotated.wraps.as_slice().len(), 2);
    assert_eq!(rotated.wraps.as_slice()[1].kek_ref().as_str(), customer.as_str());
    assert_eq!(primary.current(&series()).await.unwrap().reserved(), units(1));

    let historical = fixture
        .custody
        .lease_for_open(&primary, first.key_ref(), &first.wraps)
        .await
        .unwrap();
    assert!(first.data_key.expose_secret() == historical.data_key.expose_secret());
}

#[derive(Clone, Default)]
struct RecordingInvalidation {
    published: Arc<AtomicUsize>,
    fail: Arc<Mutex<bool>>,
}

#[async_trait::async_trait]
impl crate::journal_invalidation_publisher::JournalInvalidationPublish for RecordingInvalidation {
    async fn publish_key_use_denied(
        &self,
        published_series: &SeriesId,
    ) -> Result<u64, crate::journal_invalidation_publisher::JournalInvalidationPublishError> {
        assert_eq!(published_series, &series());
        if *self.fail.lock().expect("fail lock") {
            return Err(crate::journal_invalidation_publisher::JournalInvalidationPublishError::Encode);
        }
        Ok(self.published.fetch_add(1, Ordering::SeqCst) as u64 + 1)
    }
}

#[tokio::test]
async fn mandatory_key_use_denied_publishes_before_returning_denied() {
    let fixture = fixture();
    let platform = install_platform(&fixture);
    fixture.admission.pause(&platform);
    let keys = KeyCustodyTokenSetKeySeries::new(
        fixture.current.clone(),
        fixture.history.clone(),
        fixture.tiers.clone(),
        fixture.admission.clone(),
    );
    let publisher = RecordingInvalidation::default();
    let custody = JournalGenerationCustody::with_invalidations(
        keys,
        fixture.kms.clone(),
        tenant(),
        series(),
        JOURNAL,
        Arc::new(publisher.clone()),
    )
    .expect("custody");

    assert!(matches!(
        JournalGenerationCustodyPort::prepare(&custody, &key_ref(1)).await,
        Err(JournalGenerationCustodyError::Denied)
    ));
    assert_eq!(publisher.published.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn publish_failure_fails_closed_instead_of_silent_denial() {
    let fixture = fixture();
    let platform = install_platform(&fixture);
    fixture.admission.pause(&platform);
    let keys = KeyCustodyTokenSetKeySeries::new(
        fixture.current.clone(),
        fixture.history.clone(),
        fixture.tiers.clone(),
        fixture.admission.clone(),
    );
    let publisher = RecordingInvalidation {
        fail: Arc::new(Mutex::new(true)),
        ..RecordingInvalidation::default()
    };
    let custody = JournalGenerationCustody::with_invalidations(
        keys,
        fixture.kms,
        tenant(),
        series(),
        JOURNAL,
        Arc::new(publisher.clone()),
    )
    .expect("custody");

    assert!(matches!(
        JournalGenerationCustodyPort::prepare(&custody, &key_ref(1)).await,
        Err(JournalGenerationCustodyError::Invalidation(_))
    ));
    assert_eq!(publisher.published.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn wrap_mismatch_denial_does_not_publish_invalidation() {
    let fixture = fixture();
    install_customer_managed(&fixture);
    let wraps = JournalGenerationCustodyPort::prepare(&fixture.custody, &key_ref(1))
        .await
        .expect("prepare");
    let keys = KeyCustodyTokenSetKeySeries::new(
        fixture.current.clone(),
        fixture.history.clone(),
        fixture.tiers.clone(),
        fixture.admission.clone(),
    );
    let publisher = RecordingInvalidation::default();
    let custody = JournalGenerationCustody::with_invalidations(
        keys,
        fixture.kms,
        tenant(),
        series(),
        JOURNAL,
        Arc::new(publisher.clone()),
    )
    .expect("custody");
    let reordered = ShareWraps::new(vec![
        ShareWrap::new(
            wraps.as_slice()[1].kek_ref().clone(),
            wraps.as_slice()[1].wrapping_algorithm(),
            wraps.as_slice()[1].wrapped_dek().clone(),
        ),
        ShareWrap::new(
            wraps.as_slice()[0].kek_ref().clone(),
            wraps.as_slice()[0].wrapping_algorithm(),
            wraps.as_slice()[0].wrapped_dek().clone(),
        ),
    ])
    .expect("reordered wraps");

    assert!(matches!(
        JournalGenerationCustodyPort::verify(&custody, &key_ref(1), &reordered).await,
        Err(JournalGenerationCustodyError::Denied | JournalGenerationCustodyError::Invalid)
    ));
    assert!(matches!(
        custody.open_stored(&key_ref(1), &reordered).await,
        Err(JournalGenerationCustodyError::Denied | JournalGenerationCustodyError::Invalid)
    ));
    assert_eq!(publisher.published.load(Ordering::SeqCst), 0);

    fixture.admission.pause(&key(wraps.as_slice()[0].kek_ref().as_str()));
    assert!(matches!(
        custody.open_stored(&key_ref(1), &wraps).await,
        Err(JournalGenerationCustodyError::Denied)
    ));
    assert_eq!(publisher.published.load(Ordering::SeqCst), 1);
}
