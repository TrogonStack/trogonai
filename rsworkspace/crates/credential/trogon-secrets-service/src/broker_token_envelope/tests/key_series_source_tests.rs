use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};

use buffa::MessageField;
use trogon_decider::EventEncode;
use trogon_decider_runtime::{
    Event, EventId, Headers, ReadStreamRequest, ReadStreamResponse, StreamEvent, StreamPosition, StreamRead,
};
use trogon_key_custody::KeyBackendEvent;
use trogon_key_custody::default_key::{DEFAULT_KEY_EVENT_TYPE, DefaultKeyEvent, default_key_stream_id};
use trogon_key_custody::{
    AuthoritativeRegistration, KeyCustodyProjection, ProjectedAdmission, ProjectedBinding, ProjectedCapability,
    ProjectedKeyState, ProjectedKeyStateObservation, ProjectedLifecycle, ProjectedRegistration,
};
use trogon_key_management::test_support::InMemoryKeyManagement;
use trogon_key_management::{
    KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability, KeyOperationError, KeyPurpose,
    KeyRef, KeyState, KeyUseDenialReason, TenantId,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::platform::key_custody::v1alpha1 as pb;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::broker_token_envelope::{
    CurrentKeyError, CurrentTokenSetKey, DefaultKeyHistory, HistoricalKey, KeyCustodyTier, KeyCustodyTokenSetKeySeries,
    TenantKeyTier, TenantKeyTierError, TenantKeyTierSource, TokenSetKeyHistory, TokenSetKeyHistoryError,
};

use super::*;

const PURPOSE: &str = "sealing";

fn tenant() -> TenantId {
    TenantId::new(TENANT).expect("tenant")
}

fn purpose() -> KeyPurpose {
    KeyPurpose::new(PURPOSE).expect("purpose")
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

struct FailingCurrent(CurrentKeyError);

impl CurrentTokenSetKey for FailingCurrent {
    async fn current_key(&self, _tenant: &TenantId, _purpose: &KeyPurpose) -> Result<Option<KeyRef>, CurrentKeyError> {
        Err(self.0)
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

type TestSource = KeyCustodyTokenSetKeySeries<FakeCurrent, FakeHistory, FakeTiers, FixtureAdmission>;

fn source() -> (TestSource, FakeHistory, FakeTiers, FixtureAdmission) {
    let entries = Arc::new(Mutex::new(Vec::new()));
    let history = FakeHistory {
        entries: Arc::clone(&entries),
    };
    let current = FakeCurrent { entries };
    let tiers = FakeTiers::default();
    let admission = FixtureAdmission::default();
    (
        KeyCustodyTokenSetKeySeries::new(current, history.clone(), tiers.clone(), admission.clone()),
        history,
        tiers,
        admission,
    )
}

fn install(kms: &InMemoryKeyManagement, key_ref: &KeyRef, material: [u8; 32]) {
    kms.install_key(key_ref.clone(), tenant(), purpose(), Zeroizing::new(material))
        .expect("install key");
}

fn seal_binding(generation: u64) -> TokenSetSealBinding {
    binding(TENANT, CredentialPurpose::Live, generation)
}

fn wrap_refs(sealed: &[u8]) -> Vec<String> {
    TokenSetEnvelope::decode(sealed)
        .expect("decode")
        .wraps
        .into_iter()
        .map(|wrap| wrap.kek_ref)
        .collect()
}

#[tokio::test]
async fn rotation_keeps_the_old_envelope_on_its_stored_key_and_generation() {
    let kms = InMemoryKeyManagement::default();
    let first = key("first");
    let second = key("second");
    install(&kms, &first, [1; 32]);
    install(&kms, &second, [2; 32]);

    let (source, history, tiers, admission) = source();
    history.lock().push(historical(1, &first));
    tiers.insert(&first, TenantKeyTier::Platform);
    tiers.insert(&second, TenantKeyTier::Platform);
    admission.insert(key_binding(&first, KeyState::Active));
    admission.insert(key_binding(&second, KeyState::Active));

    let envelope = KsmTokenSetEnvelope::new(source, kms);
    let old = envelope
        .seal(&plaintext(1), &seal_binding(1), &correlation())
        .await
        .expect("seal first generation");
    assert_eq!(wrap_refs(&old), vec!["first".to_owned()]);
    assert_eq!(TokenSetEnvelope::decode(&old).expect("decode").generation, 1);

    history.lock().push(historical(2, &second));
    let fresh = envelope
        .seal(&plaintext(1), &seal_binding(1), &correlation())
        .await
        .expect("seal second generation");
    assert_eq!(wrap_refs(&fresh), vec!["second".to_owned()]);
    assert_eq!(TokenSetEnvelope::decode(&fresh).expect("decode").generation, 2);

    let opened = envelope
        .open(&old, &seal_binding(1), &correlation())
        .await
        .expect("old envelope keeps its stored key");
    assert_eq!(opened.access_token.as_str(), "access-token");
}

#[tokio::test]
async fn customer_managed_seal_uses_platform_then_customer_share() {
    let kms = InMemoryKeyManagement::default();
    let platform = key("platform");
    let customer_one = key("customer-one");
    let customer_two = key("customer-two");
    for (key_ref, material) in [(&platform, [1; 32]), (&customer_one, [2; 32]), (&customer_two, [3; 32])] {
        install(&kms, key_ref, material);
    }

    let (source, history, tiers, admission) = source();
    history
        .lock()
        .extend([historical(1, &platform), historical(2, &customer_one)]);
    tiers.insert(&platform, TenantKeyTier::Platform);
    tiers.insert(&customer_one, TenantKeyTier::CustomerManaged);
    tiers.insert(&customer_two, TenantKeyTier::CustomerManaged);
    admission.insert(key_binding(&platform, KeyState::Active));
    admission.insert(key_binding(&customer_one, KeyState::Active));
    admission.insert(key_binding(&customer_two, KeyState::Active));

    let envelope = KsmTokenSetEnvelope::new(source, kms);
    let old = envelope
        .seal(&plaintext(1), &seal_binding(1), &correlation())
        .await
        .expect("seal customer managed");
    assert_eq!(wrap_refs(&old), vec!["platform".to_owned(), "customer-one".to_owned()]);

    history.lock().push(historical(3, &customer_two));
    let fresh = envelope
        .seal(&plaintext(1), &seal_binding(1), &correlation())
        .await
        .expect("seal rotated customer key");
    assert_eq!(
        wrap_refs(&fresh),
        vec!["platform".to_owned(), "customer-two".to_owned()]
    );

    envelope
        .open(&old, &seal_binding(1), &correlation())
        .await
        .expect("old customer-managed envelope keeps both stored shares");
}

#[tokio::test]
async fn tier_upgrade_keeps_the_old_platform_envelope_open() {
    let kms = InMemoryKeyManagement::default();
    let platform = key("platform");
    let customer = key("customer");
    install(&kms, &platform, [1; 32]);
    install(&kms, &customer, [2; 32]);

    let (source, history, tiers, admission) = source();
    history.lock().push(historical(1, &platform));
    tiers.insert(&platform, TenantKeyTier::Platform);
    tiers.insert(&customer, TenantKeyTier::CustomerManaged);
    admission.insert(key_binding(&platform, KeyState::Active));
    admission.insert(key_binding(&customer, KeyState::Active));

    let envelope = KsmTokenSetEnvelope::new(source, kms);
    let old = envelope
        .seal(&plaintext(1), &seal_binding(1), &correlation())
        .await
        .expect("seal platform tier");
    assert_eq!(wrap_refs(&old), vec!["platform".to_owned()]);

    history.lock().push(historical(2, &customer));
    let fresh = envelope
        .seal(&plaintext(1), &seal_binding(1), &correlation())
        .await
        .expect("seal customer-managed tier");
    assert_eq!(wrap_refs(&fresh), vec!["platform".to_owned(), "customer".to_owned()]);

    envelope
        .open(&old, &seal_binding(1), &correlation())
        .await
        .expect("tier upgrade does not retarget the old envelope");
}

#[tokio::test]
async fn historical_selection_uses_the_requested_generation() {
    let (source, history, tiers, admission) = source();
    let first = key("first");
    let second = key("second");
    history.lock().extend([historical(1, &first), historical(2, &second)]);
    tiers.insert(&first, TenantKeyTier::Platform);
    tiers.insert(&second, TenantKeyTier::Platform);
    admission.insert(key_binding(&first, KeyState::Active));
    admission.insert(key_binding(&second, KeyState::Active));

    let selected = source
        .select(
            &seal_binding(1),
            Some(NonZeroU32::new(1).expect("generation")),
            &correlation(),
        )
        .await
        .expect("first generation");
    assert_eq!(selected.platform_key_ref(), &first);
    assert_eq!(selected.generation().get(), 1);

    let selected = source
        .select(
            &seal_binding(1),
            Some(NonZeroU32::new(2).expect("generation")),
            &correlation(),
        )
        .await
        .expect("second generation");
    assert_eq!(selected.platform_key_ref(), &second);
    assert_eq!(selected.generation().get(), 2);

    assert_eq!(
        source
            .select(
                &seal_binding(1),
                Some(NonZeroU32::new(3).expect("generation")),
                &correlation(),
            )
            .await
            .expect_err("absent generation"),
        TokenSetKeySelectionError::UnknownGeneration
    );
}

#[tokio::test]
async fn customer_managed_seal_fails_closed_without_platform_history() {
    let kms = InMemoryKeyManagement::default();
    let customer = key("customer");
    install(&kms, &customer, [2; 32]);

    let (source, history, tiers, admission) = source();
    history.lock().push(historical(1, &customer));
    tiers.insert(&customer, TenantKeyTier::CustomerManaged);
    admission.insert(key_binding(&customer, KeyState::Active));

    let envelope = KsmTokenSetEnvelope::new(source, kms);
    assert_eq!(
        envelope
            .seal(&plaintext(1), &seal_binding(1), &correlation())
            .await
            .expect_err("no platform share"),
        TokenSetSealError::Unavailable
    );
}

#[tokio::test]
async fn open_refuses_stored_keys_that_lack_a_platform_share() {
    let (source, _, tiers, admission) = source();
    let customer = key("customer");
    tiers.insert(&customer, TenantKeyTier::CustomerManaged);
    admission.insert(key_binding(&customer, KeyState::Active));

    let error = source
        .select_stored(
            &seal_binding(1),
            NonZeroU32::new(1).expect("generation"),
            &[customer],
            &correlation(),
        )
        .await
        .expect_err("customer share without platform share");
    assert_eq!(error, TokenSetKeySelectionError::Denied);
}

#[tokio::test]
async fn open_refuses_two_platform_shares() {
    let (source, _, tiers, admission) = source();
    let first = key("first");
    let second = key("second");
    tiers.insert(&first, TenantKeyTier::Platform);
    tiers.insert(&second, TenantKeyTier::Platform);
    admission.insert(key_binding(&first, KeyState::Active));
    admission.insert(key_binding(&second, KeyState::Active));

    let error = source
        .select_stored(
            &seal_binding(1),
            NonZeroU32::new(1).expect("generation"),
            &[first, second],
            &correlation(),
        )
        .await
        .expect_err("two platform shares");
    assert_eq!(error, TokenSetKeySelectionError::Invalid);
}

#[tokio::test]
async fn pause_denies_the_old_envelope_and_a_fresh_seal() {
    let kms = InMemoryKeyManagement::default();
    let first = key("first");
    let second = key("second");
    install(&kms, &first, [1; 32]);
    install(&kms, &second, [2; 32]);

    let (source, history, tiers, admission) = source();
    history.lock().push(historical(1, &first));
    tiers.insert(&first, TenantKeyTier::Platform);
    tiers.insert(&second, TenantKeyTier::Platform);
    admission.insert(key_binding(&first, KeyState::Active));
    admission.insert(key_binding(&second, KeyState::Active));

    let envelope = KsmTokenSetEnvelope::new(source, kms);
    let old = envelope
        .seal(&plaintext(1), &seal_binding(1), &correlation())
        .await
        .expect("seal first generation");

    history.lock().push(historical(2, &second));
    envelope
        .recheck_stored_keys(&old, &seal_binding(1), &correlation())
        .await
        .expect("rotation alone leaves the stored key eligible");
    admission.pause(&first);
    assert_eq!(
        envelope
            .recheck_stored_keys(&old, &seal_binding(1), &correlation())
            .await
            .expect_err("paused stored key"),
        TokenSetOpenError::KeyDenied
    );
    assert_eq!(
        envelope
            .open(&old, &seal_binding(1), &correlation())
            .await
            .expect_err("paused stored key"),
        TokenSetOpenError::KeyDenied
    );

    let fresh = envelope
        .seal(&plaintext(1), &seal_binding(1), &correlation())
        .await
        .expect("second key remains usable");
    assert_eq!(wrap_refs(&fresh), vec!["second".to_owned()]);

    admission.pause(&second);
    assert_eq!(
        envelope
            .seal(&plaintext(1), &seal_binding(1), &correlation())
            .await
            .expect_err("paused current key"),
        TokenSetSealError::KeyDenied
    );
}

#[tokio::test]
async fn missing_key_history_is_unavailable() {
    let kms = InMemoryKeyManagement::default();
    let (source, _, _, _) = source();
    let envelope = KsmTokenSetEnvelope::new(source, kms);
    assert_eq!(
        envelope
            .seal(&plaintext(1), &seal_binding(1), &correlation())
            .await
            .expect_err("empty history"),
        TokenSetSealError::Unavailable
    );
}

#[tokio::test]
async fn current_key_failures_keep_their_classification() {
    let denied = KeyCustodyTokenSetKeySeries::new(
        FailingCurrent(CurrentKeyError::Denied),
        FakeHistory::default(),
        FakeTiers::default(),
        FixtureAdmission::default(),
    );
    assert_eq!(
        denied
            .select(&seal_binding(1), None, &correlation())
            .await
            .expect_err("denied current key"),
        TokenSetKeySelectionError::Denied
    );

    let unavailable = KeyCustodyTokenSetKeySeries::new(
        FailingCurrent(CurrentKeyError::Unavailable),
        FakeHistory::default(),
        FakeTiers::default(),
        FixtureAdmission::default(),
    );
    assert_eq!(
        unavailable
            .select(&seal_binding(1), None, &correlation())
            .await
            .expect_err("unavailable current key"),
        TokenSetKeySelectionError::Unavailable
    );
}

#[tokio::test]
async fn authorize_current_keys_returns_the_platform_share() {
    let (source, history, tiers, admission) = source();
    let platform = key("platform");
    history.lock().push(historical(1, &platform));
    tiers.insert(&platform, TenantKeyTier::Platform);
    admission.insert(key_binding(&platform, KeyState::Active));

    let keys = source
        .authorize_current_keys(&tenant())
        .await
        .expect("platform current keys");
    assert_eq!(keys, vec![platform]);
}

#[tokio::test]
async fn authorize_current_keys_orders_platform_then_customer_share() {
    let (source, history, tiers, admission) = source();
    let platform = key("platform");
    let customer = key("customer");
    history
        .lock()
        .extend([historical(1, &platform), historical(2, &customer)]);
    tiers.insert(&platform, TenantKeyTier::Platform);
    tiers.insert(&customer, TenantKeyTier::CustomerManaged);
    admission.insert(key_binding(&platform, KeyState::Active));
    admission.insert(key_binding(&customer, KeyState::Active));

    let keys = source
        .authorize_current_keys(&tenant())
        .await
        .expect("customer-managed current keys");
    assert_eq!(keys, vec![platform, customer]);
}

#[tokio::test]
async fn authorize_current_keys_denies_a_paused_current_key() {
    let (source, history, tiers, admission) = source();
    let platform = key("platform");
    history.lock().push(historical(1, &platform));
    tiers.insert(&platform, TenantKeyTier::Platform);
    admission.insert(key_binding(&platform, KeyState::Active));
    admission.pause(&platform);

    assert_eq!(
        source
            .authorize_current_keys(&tenant())
            .await
            .expect_err("paused current key"),
        TokenSetKeySelectionError::Denied
    );
}

#[tokio::test]
async fn authorize_current_keys_is_unavailable_without_history() {
    let (source, _, _, _) = source();
    assert_eq!(
        source
            .authorize_current_keys(&tenant())
            .await
            .expect_err("empty history"),
        TokenSetKeySelectionError::Unavailable
    );
}

#[tokio::test]
async fn authorize_current_keys_fails_closed_without_platform_history() {
    let (source, history, tiers, admission) = source();
    let customer = key("customer");
    history.lock().push(historical(1, &customer));
    tiers.insert(&customer, TenantKeyTier::CustomerManaged);
    admission.insert(key_binding(&customer, KeyState::Active));

    assert_eq!(
        source
            .authorize_current_keys(&tenant())
            .await
            .expect_err("no platform share"),
        TokenSetKeySelectionError::Unavailable
    );
}

#[tokio::test]
async fn authorize_current_keys_keeps_current_key_failure_classification() {
    let denied = KeyCustodyTokenSetKeySeries::new(
        FailingCurrent(CurrentKeyError::Denied),
        FakeHistory::default(),
        FakeTiers::default(),
        FixtureAdmission::default(),
    );
    assert_eq!(
        denied
            .authorize_current_keys(&tenant())
            .await
            .expect_err("denied current key"),
        TokenSetKeySelectionError::Denied
    );

    let unavailable = KeyCustodyTokenSetKeySeries::new(
        FailingCurrent(CurrentKeyError::Unavailable),
        FakeHistory::default(),
        FakeTiers::default(),
        FixtureAdmission::default(),
    );
    assert_eq!(
        unavailable
            .authorize_current_keys(&tenant())
            .await
            .expect_err("unavailable current key"),
        TokenSetKeySelectionError::Unavailable
    );
}

fn default_key_event(tenant: &str, purpose: &str, key_ref: &str, position: u64) -> StreamEvent {
    let event = DefaultKeyEvent::from_event(pb::default_key_event::Event::DefaultKeySet(Box::new(
        pb::DefaultKeySet {
            tenant: MessageField::some(NodeId {
                value: tenant.to_owned(),
            }),
            purpose: MessageField::some(pb::KeyPurpose {
                value: purpose.to_owned(),
            }),
            key_ref: MessageField::some(pb::KeyRef {
                value: key_ref.to_owned(),
            }),
        },
    )));
    StreamEvent {
        stream_id: default_key_stream_id(tenant, purpose),
        event: Event {
            id: EventId::from(Uuid::nil()),
            r#type: DEFAULT_KEY_EVENT_TYPE.to_owned(),
            content: event.encode().expect("encode default key event"),
            headers: Headers::new(),
        },
        stream_position: StreamPosition::try_new(position).expect("position"),
        recorded_at: Default::default(),
    }
}

#[derive(Clone, Default)]
struct FakeStream {
    events: Vec<StreamEvent>,
}

impl StreamRead<str> for FakeStream {
    type Error = Infallible;

    async fn read_stream(&self, _request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, Self::Error> {
        Ok(ReadStreamResponse {
            current_position: self.events.last().map(|event| event.stream_position),
            events: self.events.clone(),
        })
    }
}

#[tokio::test]
async fn default_key_history_reads_authoritative_ordinals() {
    let history = DefaultKeyHistory::new(FakeStream {
        events: vec![
            default_key_event(TENANT, PURPOSE, "first", 1),
            default_key_event(TENANT, PURPOSE, "second", 2),
            default_key_event(TENANT, PURPOSE, "third", 3),
        ],
    });
    let entries = history.entries(&tenant(), &purpose()).await.expect("history entries");
    assert_eq!(
        entries,
        vec![
            historical(1, &key("first")),
            historical(2, &key("second")),
            historical(3, &key("third")),
        ]
    );
}

#[tokio::test]
async fn default_key_history_refuses_a_foreign_identity() {
    let history = DefaultKeyHistory::new(FakeStream {
        events: vec![default_key_event("other-tenant", PURPOSE, "first", 1)],
    });
    assert!(matches!(
        history.entries(&tenant(), &purpose()).await,
        Err(TokenSetKeyHistoryError::Identity)
    ));
}

#[derive(Clone, Default)]
struct FakeProjection {
    bindings: Arc<Mutex<BTreeMap<String, ProjectedBinding>>>,
}

impl KeyCustodyProjection for FakeProjection {
    type Error = Infallible;

    async fn apply(&self, _event: &KeyBackendEvent) -> Result<(), Self::Error> {
        Ok(())
    }

    async fn registration(&self, _key_backend_id: &str) -> Result<Option<ProjectedRegistration>, Self::Error> {
        Ok(None)
    }

    async fn binding(&self, key_ref: &str) -> Result<Option<ProjectedBinding>, Self::Error> {
        Ok(self.bindings.lock().expect("projection lock").get(key_ref).cloned())
    }

    async fn observe_key_state(
        &self,
        _key_ref: &str,
        _observation: ProjectedKeyStateObservation,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[derive(Clone, Default)]
struct FakeAuthoritative {
    registrations: Arc<Mutex<BTreeMap<String, AuthoritativeRegistration>>>,
}

impl trogon_key_custody::AuthoritativeRegistrationReader for FakeAuthoritative {
    type Error = Infallible;

    async fn registration(&self, key_backend_id: &str) -> Result<Option<AuthoritativeRegistration>, Self::Error> {
        Ok(self
            .registrations
            .lock()
            .expect("authoritative lock")
            .get(key_backend_id)
            .cloned())
    }
}

fn projected_binding(key_ref: &KeyRef, backend: &str) -> ProjectedBinding {
    ProjectedBinding {
        key_ref: key_ref.as_str().to_owned(),
        key_backend_id: backend.to_owned(),
        tenant: TENANT.to_owned(),
        purpose: PURPOSE.to_owned(),
        capabilities: vec![ProjectedCapability::EnvelopeWrapping],
        state: ProjectedKeyState::Active,
    }
}

fn registration(backend: &str, tenant: Option<&str>) -> AuthoritativeRegistration {
    AuthoritativeRegistration {
        key_backend_id: backend.to_owned(),
        revision: 1,
        tenant: tenant.map(str::to_owned),
        lifecycle: ProjectedLifecycle::Active,
        admission: ProjectedAdmission::Enabled,
        bindings: BTreeMap::new(),
    }
}

#[tokio::test]
async fn tier_comes_from_the_authoritative_registration_owner() {
    let platform = key("platform");
    let customer = key("customer");
    let projection = FakeProjection::default();
    projection.bindings.lock().expect("projection").extend([
        (
            platform.as_str().to_owned(),
            projected_binding(&platform, "platform-backend"),
        ),
        (
            customer.as_str().to_owned(),
            projected_binding(&customer, "customer-backend"),
        ),
    ]);
    let authoritative = FakeAuthoritative::default();
    authoritative.registrations.lock().expect("authoritative").extend([
        ("platform-backend".to_owned(), registration("platform-backend", None)),
        (
            "customer-backend".to_owned(),
            registration("customer-backend", Some(TENANT)),
        ),
    ]);
    let tiers = KeyCustodyTier::new(projection, authoritative);

    assert_eq!(
        tiers.tier(&platform).await.expect("platform tier"),
        TenantKeyTier::Platform
    );
    assert_eq!(
        tiers.tier(&customer).await.expect("customer tier"),
        TenantKeyTier::CustomerManaged
    );
}

#[tokio::test]
async fn tier_refuses_a_registration_owned_by_another_tenant() {
    let customer = key("customer");
    let projection = FakeProjection::default();
    projection.bindings.lock().expect("projection").insert(
        customer.as_str().to_owned(),
        projected_binding(&customer, "customer-backend"),
    );
    let authoritative = FakeAuthoritative::default();
    authoritative.registrations.lock().expect("authoritative").insert(
        "customer-backend".to_owned(),
        registration("customer-backend", Some("other-tenant")),
    );
    let tiers = KeyCustodyTier::new(projection, authoritative);

    assert!(matches!(tiers.tier(&customer).await, Err(TenantKeyTierError::Mismatch)));
}
