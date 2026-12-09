use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};

use nkeys::KeyPair;
use trogon_decider_runtime::EventId;
use trogon_key_management::test_support::InMemoryKeyManagement;
use trogon_key_management::{
    AuthenticatedBinding, Dek, KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability,
    KeyOperationError, KeyPurpose, KeyRef, KeyState, KeyUseDenialReason, TenantId, UnwrapDek, WrapDek, WrappedDek,
};
use trogon_nats::NatsToken;
use trogon_session_store::{
    KeyManagementSealing, SealedSessionFactCodec, SessionDataKeyRef, SessionFactCodec, SessionFactContext, SessionKey,
    SessionKeyWrap, SessionSealingKeySet, SessionSealingKeySource,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::broker_token_envelope::{
    CurrentKeyError, CurrentTokenSetKey, HistoricalKey, KeyCustodyTokenSetKeySeries, TenantKeyTier, TenantKeyTierError,
    TenantKeyTierSource, TokenSetKeyHistory,
};

use super::{CustodySessionOpenKeys, SessionOpenKeyError};

const STREAM: &str = "SESSION_EVENTS";
const EVENT_TYPE: &str = "trogonai.session.sessions.v1alpha1.SessionStarted";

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

/// The Session writer's key selection, standing in for the lease owner.
struct WriterKeys(Vec<KeyRef>);

impl SessionSealingKeySource for WriterKeys {
    type Error = Infallible;

    async fn current_key(&self, context: &SessionFactContext) -> Result<SessionSealingKeySet, Self::Error> {
        Ok(SessionSealingKeySet::new(
            context.series(),
            NonZeroU32::new(3).expect("generation"),
            self.0.clone(),
        )
        .expect("key set"))
    }

    async fn stored_key(
        &self,
        _context: &SessionFactContext,
        _key_ref: &SessionDataKeyRef,
        _wraps: &[SessionKeyWrap],
    ) -> Result<SessionSealingKeySet, Self::Error> {
        unreachable!("the writer fixture only seals")
    }
}

struct NoCurrent;

impl CurrentTokenSetKey for NoCurrent {
    async fn current_key(&self, _tenant: &TenantId, _purpose: &KeyPurpose) -> Result<Option<KeyRef>, CurrentKeyError> {
        Err(CurrentKeyError::Unavailable)
    }
}

struct NoHistory;

impl TokenSetKeyHistory for NoHistory {
    type Error = Infallible;

    async fn entries(&self, _tenant: &TenantId, _purpose: &KeyPurpose) -> Result<Vec<HistoricalKey>, Self::Error> {
        Ok(Vec::new())
    }
}

#[derive(Clone, Default)]
struct Tiers(Arc<Mutex<BTreeMap<String, TenantKeyTier>>>);

impl TenantKeyTierSource for Tiers {
    async fn tier(&self, key: &KeyRef) -> Result<TenantKeyTier, TenantKeyTierError> {
        self.0
            .lock()
            .expect("tier lock")
            .get(key.as_str())
            .copied()
            .ok_or(TenantKeyTierError::UnknownKey)
    }
}

#[derive(Clone, Default)]
struct Admission {
    bindings: Arc<Mutex<BTreeMap<String, KeyBinding>>>,
    paused: Arc<Mutex<BTreeSet<String>>>,
}

impl KeyAdmissionView for Admission {
    async fn binding(&self, key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        let binding = self
            .bindings
            .lock()
            .expect("binding lock")
            .get(key.as_str())
            .cloned()
            .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))?;
        if !self.paused.lock().expect("pause lock").contains(key.as_str()) {
            return Ok(binding);
        }
        Ok(KeyBinding::new(
            binding.key_ref().clone(),
            binding.tenant().clone(),
            binding.purpose().clone(),
            binding.state(),
            KeyAdmission::Paused,
            binding.lifecycle(),
            binding.capabilities().to_vec(),
        ))
    }
}

type ReaderCodec = SealedSessionFactCodec<
    KeyManagementSealing<
        CustodySessionOpenKeys<KeyCustodyTokenSetKeySeries<NoCurrent, NoHistory, Tiers, Admission>>,
        SharedKms,
    >,
>;

struct Fixture {
    tenant: String,
    kms: SharedKms,
    tiers: Tiers,
    admission: Admission,
}

impl Fixture {
    fn new() -> Self {
        Self {
            tenant: KeyPair::new_account().public_key(),
            kms: SharedKms(Arc::new(InMemoryKeyManagement::default())),
            tiers: Tiers::default(),
            admission: Admission::default(),
        }
    }

    fn key(&self, name: &str, tier: TenantKeyTier, material: u8) -> KeyRef {
        let key_ref = KeyRef::new(name).expect("key ref");
        let tenant = TenantId::new(&self.tenant).expect("tenant");
        let purpose = KeyPurpose::new("sealing").expect("purpose");
        self.kms
            .0
            .install_key(
                key_ref.clone(),
                tenant.clone(),
                purpose.clone(),
                Zeroizing::new([material; 32]),
            )
            .expect("install key");
        self.tiers.0.lock().expect("tier lock").insert(name.to_owned(), tier);
        self.admission.bindings.lock().expect("binding lock").insert(
            name.to_owned(),
            KeyBinding::new(
                key_ref.clone(),
                tenant,
                purpose,
                KeyState::Active,
                KeyAdmission::Enabled,
                KeyBackendLifecycle::Active,
                vec![KeyCapability::EnvelopeWrapping],
            ),
        );
        key_ref
    }

    fn pause(&self, key: &KeyRef) {
        self.admission
            .paused
            .lock()
            .expect("pause lock")
            .insert(key.as_str().to_owned());
    }

    fn writer(&self, keys: Vec<KeyRef>) -> SealedSessionFactCodec<KeyManagementSealing<WriterKeys, SharedKms>> {
        SealedSessionFactCodec::new(
            KeyManagementSealing::new(WriterKeys(keys), self.kms.clone()),
            self.tenant.as_str(),
            STREAM,
        )
        .expect("writer codec")
    }

    fn reader(&self) -> ReaderCodec {
        let keys = KeyCustodyTokenSetKeySeries::new(NoCurrent, NoHistory, self.tiers.clone(), self.admission.clone());
        SealedSessionFactCodec::new(
            KeyManagementSealing::new(CustodySessionOpenKeys::new(keys), self.kms.clone()),
            self.tenant.as_str(),
            STREAM,
        )
        .expect("reader codec")
    }
}

fn session() -> SessionKey {
    SessionKey::new(NatsToken::new("sessions-native").expect("namespace"), "session-1").expect("session key")
}

fn event_id() -> EventId {
    EventId::new(Uuid::from_bytes([0x42; 16]))
}

const ORIGINAL: &[u8] = b"\x00session fact\xff";

#[tokio::test]
async fn opens_a_fact_sealed_under_custody_authorized_platform_and_customer_shares() {
    let fixture = Fixture::new();
    let platform = fixture.key("platform", TenantKeyTier::Platform, 1);
    let customer = fixture.key("customer", TenantKeyTier::CustomerManaged, 2);
    let sealed = fixture
        .writer(vec![platform, customer])
        .seal(&session(), event_id(), EVENT_TYPE, ORIGINAL)
        .await
        .expect("seal");

    let opened = fixture
        .reader()
        .open(&session(), event_id(), EVENT_TYPE, &sealed)
        .await
        .expect("open");

    assert_eq!(opened, ORIGINAL);
}

#[tokio::test]
async fn refuses_to_seal_new_session_facts() {
    let fixture = Fixture::new();
    fixture.key("platform", TenantKeyTier::Platform, 1);

    let error = fixture
        .reader()
        .seal(&session(), event_id(), EVENT_TYPE, ORIGINAL)
        .await
        .expect_err("the Broker reader must not seal");

    assert!(
        std::error::Error::source(&error)
            .and_then(|source| source.source())
            .and_then(|source| source.downcast_ref::<SessionOpenKeyError>())
            == Some(&SessionOpenKeyError::SealNotOwned),
        "unexpected error: {error:?}"
    );
}

#[tokio::test]
async fn denies_an_open_once_a_stored_share_is_paused() {
    let fixture = Fixture::new();
    let platform = fixture.key("platform", TenantKeyTier::Platform, 1);
    let customer = fixture.key("customer", TenantKeyTier::CustomerManaged, 2);
    let sealed = fixture
        .writer(vec![platform, customer.clone()])
        .seal(&session(), event_id(), EVENT_TYPE, ORIGINAL)
        .await
        .expect("seal");
    fixture.pause(&customer);

    fixture
        .reader()
        .open(&session(), event_id(), EVENT_TYPE, &sealed)
        .await
        .expect_err("a paused customer share vetoes the open");
}

#[tokio::test]
async fn denies_an_open_whose_first_share_is_not_the_platform_share() {
    let fixture = Fixture::new();
    let customer = fixture.key("customer", TenantKeyTier::CustomerManaged, 2);
    let sealed = fixture
        .writer(vec![customer])
        .seal(&session(), event_id(), EVENT_TYPE, ORIGINAL)
        .await
        .expect("seal");

    fixture
        .reader()
        .open(&session(), event_id(), EVENT_TYPE, &sealed)
        .await
        .expect_err("a customer-only envelope lacks the platform share");
}
