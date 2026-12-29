//! Broker ACL probes for separate least-privilege Session lease identities.
//!
//! Mirrors the platform-account conventions in
//! `docs/reference/session-sealing-leases.md` and the established native issuer
//! TLS fixture: issuer and monitor stay trusted, workloads publish only their
//! exact lease subjects and subscribe only to their scoped inbox.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_nats::ServerError;
use async_nats::jetstream::stream::{Config, DiscardPolicy, StorageType};
use nkeys::{KeyPair, XKey};
use serde_json::json;
use tokio::sync::mpsc::{self, Receiver};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_identity_types::{PrincipalId, PrincipalKind, SubjectPrincipal};
use trogon_key_custody::session_generation::{SEALING_DATA_KEYS_BUCKET, SessionGeneration, SessionGenerationRegistry};
use trogon_key_custody::session_invalidation::SessionInvalidationWatch;
use trogon_key_management::test_support::InMemoryKeyManagement;
use trogon_key_management::{
    AuthenticatedBinding, Dek, KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability,
    KeyOperationError, KeyPurpose, KeyRef, KeyState, KeyUseDenialReason, TenantId, UnwrapDek, WrapDek, WrappedDek,
};
use trogon_nats::test_support::TlsJetStreamCluster;
use trogon_nats::{
    ClientCertificate, DottedNatsToken, NatsConfig, NatsTls, NatsToken, connect_once, connect_once_with_inbox_prefix,
};
use trogon_sealing::{LeaseForOpen, LeaseForSeal, SealingUnits, SeriesId};
use trogon_secrets_client::{
    RuntimeService, ServiceXkey, SessionInvalidationWatermark, SessionLeaseClient, SessionLeaseClientConfig,
    SessionLeaseError, SessionLeasePermission, SessionLeaseTimeout, TenantAccount as ClientTenantAccount,
    session_lease_inbox_prefix,
};
use trogon_std::env::InMemoryEnv;
use trogon_std::time::SystemClock;
use trogon_std::tls::install_default_crypto_provider;
use zeroize::Zeroizing;

use crate::AdmissionLimit;
use crate::TenantAccount;
use crate::broker_token_envelope::{
    CurrentKeyError, CurrentTokenSetKey, HistoricalKey, KeyCustodyTokenSetKeySeries, TenantKeyTier, TenantKeyTierError,
    TenantKeyTierSource, TokenSetKeyHistory,
};
use crate::session_generation_custody::SessionGenerationCustody;
use crate::session_lease_access::{SESSION_EVENTS_STORE, SessionLeaseOperation as GrantOperation, SessionLeaseScope};
use crate::session_lease_issuer::{
    NativeSessionLeaseIssuer, NativeSessionLeaseIssuerError, SessionLeaseBackendReconciliation,
};
use crate::session_lease_section_wire::{SessionLeaseGrantWire, SessionLeaseSectionWire};
use crate::session_lease_startup::{SessionLeaseStartup, SessionLeaseStartupPolicy};

const ACCOUNT: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const WAIT: Duration = Duration::from_secs(5);
const PROBE: Duration = Duration::from_secs(2);

fn tenant_id() -> TenantId {
    TenantId::new(ACCOUNT).expect("tenant")
}

fn series() -> SeriesId {
    format!("{ACCOUNT}.{SESSION_EVENTS_STORE}").parse().expect("series")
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
        tenant_id(),
        purpose(),
        state,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
        vec![KeyCapability::EnvelopeWrapping],
    )
}

fn service_principal(id: &str) -> SubjectPrincipal {
    SubjectPrincipal::from_principal(PrincipalKind::Service, &PrincipalId::new(id).unwrap())
}

fn grant_scope(tenant: &TenantAccount, id: &str, operation: GrantOperation) -> SessionLeaseScope {
    SessionLeaseScope::from_fields(tenant.clone(), service_principal(id), operation).unwrap()
}

fn runtime_service(id: &str) -> RuntimeService {
    RuntimeService::new(&RuntimeServiceId::new(id).unwrap()).unwrap()
}

fn client_tenant(tenant: &TenantAccount) -> ClientTenantAccount {
    ClientTenantAccount::parse(tenant.as_str()).unwrap()
}

fn pinned_service_xkey(service: &XKey) -> ServiceXkey {
    ServiceXkey::from_public_key(&service.public_key()).unwrap()
}

fn startup_policy(tenant: &TenantAccount) -> SessionLeaseStartupPolicy {
    let wire = SessionLeaseSectionWire {
        boot_file: None,
        enabled: Some(true),
        tenant: Some(tenant.as_str().to_owned()),
        capacity: Some(3),
        grants: vec![
            SessionLeaseGrantWire {
                service: "writer".to_owned(),
                operation: "seal".to_owned(),
            },
            SessionLeaseGrantWire {
                service: "writer".to_owned(),
                operation: "open".to_owned(),
            },
            SessionLeaseGrantWire {
                service: "reader".to_owned(),
                operation: "open".to_owned(),
            },
        ],
    };
    match SessionLeaseStartup::from_wire(wire, &InMemoryEnv::new()).expect("policy") {
        SessionLeaseStartup::Enabled(policy) => {
            assert_eq!(policy.capacity(), NonZeroUsize::new(3).unwrap());
            assert_eq!(policy.scopes().len(), 3);
            policy
        }
        SessionLeaseStartup::Disabled => panic!("expected enabled Session lease policy"),
    }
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
}

impl FixtureAdmission {
    fn insert(&self, binding: KeyBinding) {
        self.bindings
            .lock()
            .expect("binding lock")
            .insert(binding.key_ref().as_str().to_owned(), binding);
    }
}

impl KeyAdmissionView for FixtureAdmission {
    async fn binding(&self, key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        self.bindings
            .lock()
            .expect("binding lock")
            .get(key.as_str())
            .cloned()
            .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))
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
type TestCustody = SessionGenerationCustody<TestKeys, SharedKms>;

struct Fixture {
    custody: TestCustody,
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
    let keys = KeyCustodyTokenSetKeySeries::new(current, history.clone(), tiers.clone(), admission.clone());
    let kms = SharedKms(Arc::new(InMemoryKeyManagement::default()));
    let custody = SessionGenerationCustody::new_for_test(keys, kms.clone(), tenant_id(), series()).expect("custody");
    Fixture {
        custody,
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
        .install_key(platform.clone(), tenant_id(), purpose(), Zeroizing::new([9u8; 32]))
        .expect("install platform");
    platform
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

/// Admits immediately and retains readiness for the serving lifetime.
struct ReadyBackend {
    retained: watch::Receiver<()>,
}

impl SessionLeaseBackendReconciliation for ReadyBackend {
    type Error = Infallible;

    async fn reconcile(&self, _generation: &SessionGeneration) -> Result<watch::Receiver<()>, Self::Error> {
        Ok(self.retained.clone())
    }
}

fn timed_client<W: SessionInvalidationWatermark>(
    nats: async_nats::Client,
    tenant: &TenantAccount,
    principal: &str,
    permission: SessionLeasePermission,
    service_xkey: ServiceXkey,
    watermark: W,
    timeout: Duration,
) -> SessionLeaseClient<async_nats::Client, SystemClock, W> {
    let config = SessionLeaseClientConfig::new(
        client_tenant(tenant),
        runtime_service(principal),
        permission,
        service_xkey,
    )
    .with_timeout(SessionLeaseTimeout::new(timeout).expect("lease timeout"));
    SessionLeaseClient::new(nats, SystemClock, config, watermark)
}

async fn connect_scoped(
    cluster: &TlsJetStreamCluster,
    identity: &NatsToken,
    tenant: &TenantAccount,
    principal: &str,
) -> async_nats::Client {
    let config = cluster.config(identity).expect("mapped certificate");
    let prefix = session_lease_inbox_prefix(&client_tenant(tenant), &runtime_service(principal))
        .expect("caller-scoped inbox prefix");
    connect_once_with_inbox_prefix(&config, config.auth.clone(), WAIT, &prefix)
        .await
        .expect("scoped connect")
}

async fn caught_up(rx: &mut trogon_key_custody::session_invalidation::SessionInvalidationReceiver, revision: u64) {
    tokio::time::timeout(WAIT, async {
        while !rx.require_ready().is_ok_and(|state| state.applied() >= revision) {
            rx.changed().await.unwrap();
        }
    })
    .await
    .expect("watch caught up");
}

fn client_certificate_paths(config: &NatsConfig) -> (&std::path::Path, &std::path::Path, &std::path::Path) {
    let NatsTls::Enabled {
        ca: Some(ca),
        client_cert: Some(ClientCertificate { cert, key }),
    } = config.tls.as_ref().expect("tls enabled")
    else {
        panic!("cluster identity must carry a verified client certificate");
    };
    (
        ca.path().expect("ca path"),
        cert.path().expect("cert path"),
        key.path().expect("key path"),
    )
}

async fn connect_with_errors(
    config: &NatsConfig,
    inbox: Option<&DottedNatsToken>,
) -> (async_nats::Client, Receiver<ServerError>) {
    install_default_crypto_provider();
    let (ca, cert, key) = client_certificate_paths(config);
    let (send, errors) = mpsc::channel(16);
    let mut options = async_nats::ConnectOptions::new()
        .require_tls(true)
        .add_root_certificates(ca.to_path_buf())
        .add_client_certificate(cert.to_path_buf(), key.to_path_buf())
        .event_callback(move |event| {
            let send = send.clone();
            async move {
                if let async_nats::Event::ServerError(error) = event {
                    let _ = send.try_send(error);
                }
            }
        });
    if let Some(inbox) = inbox {
        options = options.custom_inbox_prefix(inbox.as_str());
    }
    let client = options
        .connection_timeout(WAIT)
        .connect(config.servers.clone())
        .await
        .expect("TLS connect");
    assert!(client.server_info().tls_required);
    (client, errors)
}

async fn denied_publish(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) {
    client
        .publish(subject.to_owned(), vec![1].into())
        .await
        .expect("local publish");
    client.flush().await.expect("flush");
    let error = tokio::time::timeout(PROBE, errors.recv())
        .await
        .expect("publish denial")
        .expect("broker denial");
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Publish to {subject:?}"))
    );
}

async fn denied_subscription(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) {
    let _subscription = client.subscribe(subject.to_owned()).await.expect("local subscribe");
    client.flush().await.expect("flush");
    let error = tokio::time::timeout(PROBE, errors.recv())
        .await
        .expect("subscribe denial")
        .expect("broker denial");
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Subscription to {subject:?}"))
    );
}

async fn allowed(client: &async_nats::Client, errors: &mut Receiver<ServerError>) {
    client.flush().await.expect("flush");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(errors.try_recv().is_err(), "expected an authorized operation");
}

#[tokio::test]
async fn separate_least_privilege_identities_confine_session_lease_subjects_and_serve_authorized_path() {
    let tenant = TenantAccount::parse(ACCOUNT).expect("fixture account");
    let foreign = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("foreign tenant");
    assert_ne!(tenant.as_str(), foreign.as_str());

    let writer_seal = grant_scope(&tenant, "writer", GrantOperation::Seal).subject();
    let writer_open = grant_scope(&tenant, "writer", GrantOperation::Open).subject();
    let reader_open = grant_scope(&tenant, "reader", GrantOperation::Open).subject();
    let reader_seal = grant_scope(&tenant, "reader", GrantOperation::Seal).subject();
    let foreign_seal = grant_scope(&foreign, "writer", GrantOperation::Seal).subject();
    let foreign_open = grant_scope(&foreign, "writer", GrantOperation::Open).subject();
    let writer_inbox = format!("_INBOX.{}.service.writer.session-lease", tenant.as_str());
    let reader_inbox = format!("_INBOX.{}.service.reader.session-lease", tenant.as_str());
    let foreign_inbox = format!("_INBOX.{}.service.writer.session-lease", foreign.as_str());
    let lease_queue = format!("{}.sealing.v1.lease.service.*.SESSION_EVENTS.*", tenant.as_str());
    let series_kv = format!("$KV.SEALING_DATA_KEYS.{}.{}", tenant.as_str(), SESSION_EVENTS_STORE);
    let invalidation_key = format!("$KV.SEALING_KEY_INVALIDATIONS.{tenant}.SESSION_EVENTS");
    let registry_info = "$JS.API.STREAM.INFO.KV_SEALING_DATA_KEYS";
    let invalidation_info = "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS";

    let bootstrap = NatsToken::new("bootstrap").unwrap();
    let monitor = NatsToken::new("monitor").unwrap();
    let issuer = NatsToken::new("issuer").unwrap();
    let writer = NatsToken::new("writer").unwrap();
    let reader = NatsToken::new("reader").unwrap();
    let unrelated = NatsToken::new("unrelated").unwrap();

    let cluster = TlsJetStreamCluster::start(&[
        (
            bootstrap.clone(),
            json!({
                "publish": [
                    "$JS.API.INFO",
                    "$JS.API.STREAM.CREATE.KV_SEALING_DATA_KEYS",
                    "$JS.API.STREAM.CREATE.KV_SEALING_KEY_INVALIDATIONS",
                    "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS",
                    invalidation_key
                ],
                "subscribe": ["_INBOX.>"]
            }),
        ),
        (
            monitor.clone(),
            json!({
                "publish": [
                    invalidation_info,
                    "$JS.API.STREAM.MSG.GET.KV_SEALING_KEY_INVALIDATIONS",
                    "$JS.API.CONSUMER.CREATE.KV_SEALING_KEY_INVALIDATIONS",
                    "$JS.FC.KV_SEALING_KEY_INVALIDATIONS.>"
                ],
                "subscribe": ["_INBOX.monitor.>"]
            }),
        ),
        (
            issuer.clone(),
            json!({
                "publish": [
                    registry_info,
                    "$JS.API.STREAM.MSG.GET.KV_SEALING_DATA_KEYS",
                    series_kv,
                    format!("{writer_inbox}.>"),
                    format!("{reader_inbox}.>")
                ],
                "subscribe": [
                    lease_queue.clone(),
                    "_INBOX.issuer.>",
                    "_INBOX.issuer-provision.>"
                ]
            }),
        ),
        (
            writer.clone(),
            json!({
                "publish": [writer_seal.clone(), writer_open.clone()],
                "subscribe": [format!("{writer_inbox}.>")]
            }),
        ),
        (
            reader.clone(),
            json!({
                "publish": [reader_open.clone()],
                "subscribe": [format!("{reader_inbox}.>")]
            }),
        ),
        (
            unrelated.clone(),
            json!({
                "publish": [foreign_seal.clone(), foreign_open.clone()],
                "subscribe": [format!("{foreign_inbox}.>")]
            }),
        ),
    ])
    .await;

    // Issuer: may join the lease queue and answer scoped inboxes; never publish
    // lease requests or watch foreign workload inboxes.
    {
        let config = cluster.config(&issuer).expect("issuer certificate");
        let (client, mut errors) =
            connect_with_errors(&config, Some(&DottedNatsToken::new("_INBOX.issuer").unwrap())).await;
        let _queue = client
            .queue_subscribe(lease_queue.clone(), "session-event-leases".into())
            .await
            .expect("issuer lease queue");
        client
            .publish(format!("{writer_inbox}.probe"), vec![1].into())
            .await
            .expect("writer reply");
        client
            .publish(format!("{reader_inbox}.probe"), vec![1].into())
            .await
            .expect("reader reply");
        allowed(&client, &mut errors).await;
        denied_publish(&client, &mut errors, &writer_seal).await;
        denied_publish(&client, &mut errors, &reader_open).await;
        denied_publish(&client, &mut errors, &foreign_seal).await;
        denied_subscription(&client, &mut errors, &format!("{writer_inbox}.>")).await;
        denied_subscription(&client, &mut errors, &format!("{reader_inbox}.>")).await;
        denied_subscription(&client, &mut errors, "_INBOX.monitor.>").await;
        denied_publish(&client, &mut errors, invalidation_info).await;
    }

    // Monitor: invalidation JetStream only; never the lease queue or workload subjects.
    {
        let config = cluster.config(&monitor).expect("monitor certificate");
        let (client, mut errors) =
            connect_with_errors(&config, Some(&DottedNatsToken::new("_INBOX.monitor").unwrap())).await;
        client
            .publish(invalidation_info.to_owned(), vec![1].into())
            .await
            .expect("invalidation info");
        allowed(&client, &mut errors).await;
        denied_subscription(&client, &mut errors, &lease_queue).await;
        denied_publish(&client, &mut errors, &writer_seal).await;
        denied_publish(&client, &mut errors, &reader_open).await;
        denied_publish(&client, &mut errors, registry_info).await;
        denied_publish(&client, &mut errors, &series_kv).await;
        denied_subscription(&client, &mut errors, &format!("{writer_inbox}.>")).await;
        denied_publish(&client, &mut errors, &format!("{writer_inbox}.probe")).await;
    }

    // Approved writer: exact seal+open subjects and own inbox only.
    {
        let config = cluster.config(&writer).expect("writer certificate");
        let prefix = session_lease_inbox_prefix(&client_tenant(&tenant), &runtime_service("writer")).unwrap();
        let (client, mut errors) = connect_with_errors(&config, Some(&prefix)).await;
        client.publish(writer_seal.clone(), vec![1].into()).await.expect("seal");
        client.publish(writer_open.clone(), vec![1].into()).await.expect("open");
        let _inbox = client.subscribe(format!("{writer_inbox}.>")).await.expect("inbox");
        allowed(&client, &mut errors).await;
        denied_publish(&client, &mut errors, &reader_open).await;
        denied_publish(&client, &mut errors, &reader_seal).await;
        denied_publish(&client, &mut errors, &foreign_seal).await;
        denied_publish(&client, &mut errors, &foreign_open).await;
        denied_subscription(&client, &mut errors, &lease_queue).await;
        denied_subscription(&client, &mut errors, &format!("{reader_inbox}.>")).await;
        denied_subscription(&client, &mut errors, &format!("{foreign_inbox}.>")).await;
        denied_publish(&client, &mut errors, registry_info).await;
        denied_publish(&client, &mut errors, &series_kv).await;
        denied_publish(&client, &mut errors, invalidation_info).await;
    }

    // Open-only reader: exact open subject only; seal and foreign subjects denied.
    {
        let config = cluster.config(&reader).expect("reader certificate");
        let prefix = session_lease_inbox_prefix(&client_tenant(&tenant), &runtime_service("reader")).unwrap();
        let (client, mut errors) = connect_with_errors(&config, Some(&prefix)).await;
        client.publish(reader_open.clone(), vec![1].into()).await.expect("open");
        let _inbox = client.subscribe(format!("{reader_inbox}.>")).await.expect("inbox");
        allowed(&client, &mut errors).await;
        denied_publish(&client, &mut errors, &reader_seal).await;
        denied_publish(&client, &mut errors, &writer_seal).await;
        denied_publish(&client, &mut errors, &writer_open).await;
        denied_publish(&client, &mut errors, &foreign_open).await;
        denied_subscription(&client, &mut errors, &lease_queue).await;
        denied_subscription(&client, &mut errors, &format!("{writer_inbox}.>")).await;
        denied_publish(&client, &mut errors, registry_info).await;
        denied_publish(&client, &mut errors, &series_kv).await;
    }

    // Unrelated tenant: may use its own subjects, never the fixture tenant's.
    {
        let config = cluster.config(&unrelated).expect("unrelated certificate");
        let prefix = session_lease_inbox_prefix(&client_tenant(&foreign), &runtime_service("writer")).unwrap();
        let (client, mut errors) = connect_with_errors(&config, Some(&prefix)).await;
        client
            .publish(foreign_seal.clone(), vec![1].into())
            .await
            .expect("foreign seal");
        client
            .publish(foreign_open.clone(), vec![1].into())
            .await
            .expect("foreign open");
        let _inbox = client
            .subscribe(format!("{foreign_inbox}.>"))
            .await
            .expect("foreign inbox");
        allowed(&client, &mut errors).await;
        denied_publish(&client, &mut errors, &writer_seal).await;
        denied_publish(&client, &mut errors, &writer_open).await;
        denied_publish(&client, &mut errors, &reader_open).await;
        denied_subscription(&client, &mut errors, &lease_queue).await;
        denied_subscription(&client, &mut errors, &format!("{writer_inbox}.>")).await;
        denied_subscription(&client, &mut errors, &format!("{reader_inbox}.>")).await;
        denied_publish(&client, &mut errors, registry_info).await;
        denied_publish(&client, &mut errors, &series_kv).await;
        denied_publish(&client, &mut errors, invalidation_info).await;
    }

    let bootstrap_config = cluster.config(&bootstrap).expect("bootstrap certificate");
    let bootstrap_client = connect_once(&bootstrap_config, bootstrap_config.auth.clone(), WAIT)
        .await
        .expect("bootstrap connect");
    let bootstrap_js = async_nats::jetstream::new(bootstrap_client);
    let _invalidations = bootstrap_js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "SEALING_KEY_INVALIDATIONS".into(),
            history: 1,
            max_age: Duration::from_secs(3600),
            num_replicas: 3,
            ..Default::default()
        })
        .await
        .expect("provision invalidation history");
    bootstrap_js
        .create_stream(durable_stream_config())
        .await
        .expect("create sealing registry");

    let issuer_config = cluster.config(&issuer).expect("issuer certificate");
    let provision_client = connect_once_with_inbox_prefix(
        &issuer_config,
        issuer_config.auth.clone(),
        WAIT,
        &DottedNatsToken::new("_INBOX.issuer-provision").unwrap(),
    )
    .await
    .expect("provision connect");
    let registry = SessionGenerationRegistry::bind(async_nats::jetstream::new(provision_client))
        .await
        .expect("bind registry");
    let fixture = fixture();
    install_platform(&fixture);
    fixture.custody.initialize(&registry).await.expect("initialize series");

    let issuer_client = connect_once_with_inbox_prefix(
        &issuer_config,
        issuer_config.auth.clone(),
        WAIT,
        &DottedNatsToken::new("_INBOX.issuer").unwrap(),
    )
    .await
    .expect("issuer connect");
    let monitor_config = cluster.config(&monitor).unwrap();
    let issuer_monitor = connect_once_with_inbox_prefix(
        &monitor_config,
        monitor_config.auth.clone(),
        WAIT,
        &DottedNatsToken::new("_INBOX.monitor").unwrap(),
    )
    .await
    .expect("issuer monitor");
    let holder_monitor = connect_once_with_inbox_prefix(
        &monitor_config,
        monitor_config.auth.clone(),
        WAIT,
        &DottedNatsToken::new("_INBOX.monitor").unwrap(),
    )
    .await
    .expect("holder monitor");
    let holder_watch = SessionInvalidationWatch::bind(
        async_nats::jetstream::new(holder_monitor),
        fixture.custody.series().clone(),
    )
    .await
    .expect("holder watch");
    let mut holding = holder_watch.subscribe();
    let holder_shutdown = CancellationToken::new();
    let holder_task = tokio::spawn(holder_watch.run(holder_shutdown.clone()));
    caught_up(&mut holding, 0).await;

    let (_withdraw, retained) = watch::channel(());
    let service_xkey = XKey::new();
    let pinned = pinned_service_xkey(&service_xkey);
    let issuer_service = NativeSessionLeaseIssuer::new(
        startup_policy(&tenant),
        fixture.custody,
        service_xkey,
        ReadyBackend { retained },
    )
    .expect("issuer");

    let shutdown = CancellationToken::new();
    let (ready_tx, ready_rx) = oneshot::channel();
    let running = tokio::spawn(issuer_service.serve_with_ready(
        issuer_client,
        issuer_monitor,
        AdmissionLimit::default(),
        shutdown.clone(),
        move || {
            let _ = ready_tx.send(());
        },
    ));
    tokio::time::timeout(WAIT, ready_rx)
        .await
        .expect("issuer ready")
        .expect("ready signal");

    let writer_nats = connect_scoped(&cluster, &writer, &tenant, "writer").await;
    let writer_client = timed_client(
        writer_nats,
        &tenant,
        "writer",
        SessionLeasePermission::Writer,
        pinned.clone(),
        holding.holder().unwrap(),
        WAIT,
    );
    assert_eq!(writer_client.subject_for_seal(), writer_seal);
    assert_eq!(writer_client.subject_for_open(), writer_open);

    let sealed = LeaseForSeal::lease_for_seal(&writer_client, &series(), units(1))
        .await
        .expect("writer seal through restricted issuer");
    assert_eq!(sealed.key_ref().generation().get(), 1);
    let opened = LeaseForOpen::lease_for_open(&writer_client, sealed.key_ref(), &sealed.wraps)
        .await
        .expect("writer open through restricted issuer");
    assert_eq!(opened.key_ref(), sealed.key_ref());

    let reader_nats = connect_scoped(&cluster, &reader, &tenant, "reader").await;
    let reader_client = timed_client(
        reader_nats.clone(),
        &tenant,
        "reader",
        SessionLeasePermission::OpenOnly,
        pinned.clone(),
        holding.holder().unwrap(),
        WAIT,
    );
    assert_eq!(reader_client.subject_for_open(), reader_open);
    assert!(matches!(
        LeaseForSeal::lease_for_seal(&reader_client, &series(), units(1)).await,
        Err(SessionLeaseError::PermissionDenied)
    ));
    let reader_open_lease = LeaseForOpen::lease_for_open(&reader_client, sealed.key_ref(), &sealed.wraps)
        .await
        .expect("open-only reader through restricted issuer");
    assert_eq!(reader_open_lease.key_ref(), sealed.key_ref());

    // Broker still blocks the open-only principal from publishing seal.
    {
        let config = cluster.config(&reader).expect("reader certificate");
        let prefix = session_lease_inbox_prefix(&client_tenant(&tenant), &runtime_service("reader")).unwrap();
        let (client, mut errors) = connect_with_errors(&config, Some(&prefix)).await;
        denied_publish(&client, &mut errors, &reader_seal).await;
        denied_publish(&client, &mut errors, &writer_seal).await;
    }

    // Unrelated tenant never reaches the issuer: publish is denied first.
    {
        let config = cluster.config(&unrelated).expect("unrelated certificate");
        let prefix = session_lease_inbox_prefix(&client_tenant(&foreign), &runtime_service("writer")).unwrap();
        let (client, mut errors) = connect_with_errors(&config, Some(&prefix)).await;
        denied_publish(&client, &mut errors, &writer_seal).await;
        denied_publish(&client, &mut errors, &reader_open).await;
    }

    assert_eq!(registry.current(&series()).await.unwrap().reserved(), units(1));

    shutdown.cancel();
    let stopped = tokio::time::timeout(WAIT, running)
        .await
        .expect("issuer stop")
        .expect("issuer task");
    assert!(
        matches!(stopped, Ok(()) | Err(NativeSessionLeaseIssuerError::Server(_))),
        "issuer stopped with {stopped:?}"
    );
    holder_shutdown.cancel();
    holder_task.await.unwrap().unwrap();
}
