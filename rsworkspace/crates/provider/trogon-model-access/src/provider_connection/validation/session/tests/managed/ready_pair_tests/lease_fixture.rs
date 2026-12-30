//! Independent Session lease issuer on three TLS JetStream nodes.
//! The Ready pair broker owns event storage. A separate creator identity
//! seals the initial history. Each supervisor connects again on replacement.
//! Only the key custody adapters are in memory.

mod journals;

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_nats::jetstream::stream::{Config, DiscardPolicy, StorageType};
use nkeys::XKey;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_identity_types::{PrincipalId, PrincipalKind, SubjectPrincipal};
use trogon_key_custody::SEALING_KEY_INVALIDATIONS_BUCKET;
use trogon_key_custody::session_generation::{SEALING_DATA_KEYS_BUCKET, SessionGenerationRegistry};
use trogon_key_custody::session_invalidation::{SessionHolderWatermark, SessionInvalidationWatch};
use trogon_key_management::TenantId;
use trogon_key_management::test_support::InMemoryKeyManagement;
use trogon_nats::{
    DottedNatsToken, NatsConfig, NatsToken, connect_once, connect_once_with_inbox_prefix,
    test_support::TlsJetStreamCluster,
};
use trogon_sealing::{InvalidationWatermark, SeriesId};
use trogon_secrets_client::{
    RuntimeService, SESSION_EVENTS_STORE, ServiceXkey, SessionLeaseClient, SessionLeaseClientConfig,
    SessionLeasePermission, SessionLeaseTimeout, TenantAccount as ClientTenantAccount,
};
use trogon_secrets_service::broker_token_envelope::KeyCustodyTokenSetKeySeries;
use trogon_secrets_service::session_generation_custody::SessionGenerationCustody;
use trogon_secrets_service::session_lease_access::{SessionLeaseGrants, SessionLeaseOperation, SessionLeaseScope};
use trogon_secrets_service::session_lease_server::SessionLeaseServer;
use trogon_secrets_service::{AdmissionLimit, SessionInvalidationPublisher, TenantAccount};
use trogon_session_store::LeasedSessionFactCodec;
use trogon_std::time::SystemClock;

use crate::provider_connection::monitored_session_writer::{
    HandoffRole, MonitoredHandoff, MonitoredSessionWriter, MonitoredSessionWriterError, OwnedHandoffRole,
};
use crate::provider_connection::session_rpc::{ManagedAssignment, PreissuedSessionReviewError, SessionStorage};
use crate::provider_connection::session_writer::{ManagedSessionFactCodec, ManagedSessionWriter};

use crate::session_lease_custody::{
    FakeCurrent, FakeHistory, FakeTiers, FixtureAdmission, SharedKms, install_platform,
};

/// Catch-up and shutdown bound for fixture watches and the lease server.
const WAIT: Duration = Duration::from_secs(15);
/// Client lease request timeout.
const LEASE_WAIT: Duration = Duration::from_secs(5);
/// Runtime service id aligned with `plan::launch_owner` (`service/supervisor`).
const SUPERVISOR: &str = "supervisor";
/// Distinct Session creator workload, separate from the supervised writer.
const CREATOR: &str = "creator";

fn service_tenant(tenant: &ClientTenantAccount) -> TenantAccount {
    TenantAccount::parse(tenant.as_str()).expect("fixture account")
}

fn tenant_id(tenant: &ClientTenantAccount) -> TenantId {
    TenantId::new(tenant.as_str()).expect("tenant")
}

fn series(tenant: &ClientTenantAccount) -> SeriesId {
    format!("{}.{}", tenant.as_str(), SESSION_EVENTS_STORE)
        .parse()
        .expect("series")
}

fn service_principal(id: &str) -> SubjectPrincipal {
    SubjectPrincipal::from_principal(PrincipalKind::Service, &PrincipalId::new(id).unwrap())
}

fn grant_scope(account: &TenantAccount, id: &str, operation: SessionLeaseOperation) -> SessionLeaseScope {
    SessionLeaseScope::from_fields(account.clone(), service_principal(id), operation).unwrap()
}

fn runtime_service(id: &str) -> RuntimeService {
    RuntimeService::new(&RuntimeServiceId::new(id).unwrap()).unwrap()
}

fn writer_config(tenant: &ClientTenantAccount, service_xkey: ServiceXkey) -> SessionLeaseClientConfig {
    SessionLeaseClientConfig::new(
        tenant.clone(),
        runtime_service(SUPERVISOR),
        SessionLeasePermission::Writer,
        service_xkey,
    )
    .with_timeout(SessionLeaseTimeout::new(LEASE_WAIT).expect("lease timeout"))
}

fn creator_config(tenant: &ClientTenantAccount, service_xkey: ServiceXkey) -> SessionLeaseClientConfig {
    SessionLeaseClientConfig::new(
        tenant.clone(),
        runtime_service(CREATOR),
        SessionLeasePermission::Writer,
        service_xkey,
    )
    .with_timeout(SessionLeaseTimeout::new(LEASE_WAIT).expect("lease timeout"))
}

fn durable_data_keys_stream() -> Config {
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

async fn caught_up(rx: &mut trogon_key_custody::session_invalidation::SessionInvalidationReceiver, revision: u64) {
    tokio::time::timeout(WAIT, async {
        while !rx.require_ready().is_ok_and(|state| state.applied() >= revision) {
            rx.changed().await.unwrap();
        }
    })
    .await
    .expect("watch caught up");
}

/// A replacement starts a new watch and drops it with its last codec.
pub(super) struct WriterWatch {
    holder: SessionHolderWatermark,
    _task: tokio_util::task::AbortOnDropHandle<()>,
}

impl InvalidationWatermark for WriterWatch {
    fn applied_revision(&self, series: &SeriesId) -> Option<u64> {
        self.holder.applied_revision(series)
    }
}

/// Live Session lease issuer and creator watch for managed writers.
///
/// The issuer and creator watches outlive individual writer watches. Call
/// [`Self::connect_writer`] after sender replacement and [`Self::creator_codec`]
/// for a separate creator lease. Call [`Self::stop`] to shut the fixture down.
pub(super) struct LeaseFixture {
    cluster: TlsJetStreamCluster,
    journals: journals::JournalIdentities,
    pub(super) kms: Arc<InMemoryKeyManagement>,
    monitor: NatsConfig,
    writer_nats: NatsConfig,
    creator_nats: NatsConfig,
    writer_config: SessionLeaseClientConfig,
    creator_config: SessionLeaseClientConfig,
    holder: SessionHolderWatermark,
    shutdown: CancellationToken,
    tasks: tokio::task::JoinSet<()>,
}

impl LeaseFixture {
    /// Boot a three-node TLS cluster with a real Session lease server for the
    /// Ready-pair tenant. Session event storage is not provisioned here.
    pub(super) async fn start(tenant: &ClientTenantAccount) -> Self {
        let account = service_tenant(tenant);
        let custody_tenant = tenant_id(tenant);
        let series = series(tenant);
        let supervisor_seal = grant_scope(&account, SUPERVISOR, SessionLeaseOperation::Seal).subject();
        let supervisor_open = grant_scope(&account, SUPERVISOR, SessionLeaseOperation::Open).subject();
        let creator_seal = grant_scope(&account, CREATOR, SessionLeaseOperation::Seal).subject();
        let creator_open = grant_scope(&account, CREATOR, SessionLeaseOperation::Open).subject();
        let writer_inbox = format!("_INBOX.{}.service.{SUPERVISOR}.session-lease", account.as_str());
        let creator_inbox = format!("_INBOX.{}.service.{CREATOR}.session-lease", account.as_str());
        let series_kv = format!("$KV.SEALING_DATA_KEYS.{}.{}", account.as_str(), SESSION_EVENTS_STORE);
        let invalidation_key = format!("$KV.SEALING_KEY_INVALIDATIONS.{}.SESSION_EVENTS", account.as_str());
        let lease_queue = format!("{}.sealing.v1.lease.service.*.SESSION_EVENTS.*", account.as_str());
        let bootstrap = NatsToken::new("bootstrap").unwrap();
        let monitor = NatsToken::new("monitor").unwrap();
        let issuer = NatsToken::new("issuer").unwrap();
        let writer = NatsToken::new("writer").unwrap();
        let creator = NatsToken::new("creator").unwrap();

        let journals = journals::JournalIdentities::new(tenant);
        let mut roles = vec![
            (
                bootstrap.clone(),
                json!({
                    "publish": [
                        "$JS.API.INFO",
                        "$JS.API.STREAM.CREATE.KV_SEALING_DATA_KEYS",
                        "$JS.API.STREAM.CREATE.KV_SEALING_KEY_INVALIDATIONS",
                        "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS"
                    ],
                    "subscribe": ["_INBOX.>"]
                }),
            ),
            (
                monitor.clone(),
                json!({
                    "publish": [
                        "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS",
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
                        "$JS.API.STREAM.INFO.KV_SEALING_DATA_KEYS",
                        "$JS.API.STREAM.MSG.GET.KV_SEALING_DATA_KEYS",
                        "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS",
                        invalidation_key,
                        series_kv,
                        format!("{writer_inbox}.>"),
                        format!("{creator_inbox}.>")
                    ],
                    "subscribe": [
                        lease_queue,
                        "_INBOX.issuer.>",
                        "_INBOX.issuer-provision.>"
                    ]
                }),
            ),
            (
                writer.clone(),
                json!({
                    "publish": [supervisor_seal, supervisor_open],
                    "subscribe": [format!("{writer_inbox}.>")]
                }),
            ),
            (
                creator.clone(),
                json!({
                    "publish": [creator_seal, creator_open],
                    "subscribe": [format!("{creator_inbox}.>")]
                }),
            ),
        ];
        roles.extend(journals.permissions());
        let cluster = TlsJetStreamCluster::start(&roles).await;

        let bootstrap_config = cluster.config(&bootstrap).expect("bootstrap certificate");
        let bootstrap_client = connect_once(&bootstrap_config, bootstrap_config.auth.clone(), WAIT)
            .await
            .expect("bootstrap connect");
        let bootstrap_js = async_nats::jetstream::new(bootstrap_client);
        bootstrap_js
            .create_key_value(async_nats::jetstream::kv::Config {
                bucket: SEALING_KEY_INVALIDATIONS_BUCKET.into(),
                history: 1,
                max_age: Duration::from_secs(3600),
                storage: StorageType::File,
                num_replicas: 3,
                ..Default::default()
            })
            .await
            .expect("provision SEALING_KEY_INVALIDATIONS");
        bootstrap_js
            .create_stream(durable_data_keys_stream())
            .await
            .expect("create sealing registry");

        let entries = Arc::new(Mutex::new(Vec::new()));
        let current = FakeCurrent {
            entries: Arc::clone(&entries),
        };
        let history = FakeHistory {
            entries: Arc::clone(&entries),
        };
        let tiers = FakeTiers::default();
        let admission = FixtureAdmission::default();
        let kms = SharedKms(Arc::new(InMemoryKeyManagement::default()));
        install_platform(&custody_tenant, &history, &tiers, &admission, &kms);

        let issuer_config = cluster.config(&issuer).expect("issuer certificate");
        let provision_client = connect_once_with_inbox_prefix(
            &issuer_config,
            issuer_config.auth.clone(),
            WAIT,
            &DottedNatsToken::new("_INBOX.issuer-provision").unwrap(),
        )
        .await
        .expect("provision connect");
        let provision_js = async_nats::jetstream::new(provision_client);
        let publisher = SessionInvalidationPublisher::bind(provision_js.clone())
            .await
            .expect("bind protected invalidation publisher");
        let keys = KeyCustodyTokenSetKeySeries::new(current, history, tiers, admission);
        let custody = SessionGenerationCustody::new(keys, kms.clone(), custody_tenant, series.clone(), publisher)
            .expect("custody");
        let registry = SessionGenerationRegistry::bind(provision_js)
            .await
            .expect("bind registry");
        custody.initialize(&registry).await.expect("initialize series");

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

        let issuer_watch = SessionInvalidationWatch::bind(async_nats::jetstream::new(issuer_monitor), series.clone())
            .await
            .expect("issuer watch");
        let mut issuing = issuer_watch.subscribe();
        let shutdown = CancellationToken::new();
        let mut tasks = tokio::task::JoinSet::new();
        let stop = shutdown.child_token();
        tasks.spawn(async move {
            issuer_watch.run(stop).await.expect("issuer watch");
        });

        let holder_watch = SessionInvalidationWatch::bind(async_nats::jetstream::new(holder_monitor), series)
            .await
            .expect("holder watch");
        let mut holding = holder_watch.subscribe();
        let stop = shutdown.child_token();
        tasks.spawn(async move {
            holder_watch.run(stop).await.expect("holder watch");
        });

        caught_up(&mut issuing, 0).await;
        caught_up(&mut holding, 0).await;
        let holder = holding.holder().expect("holder watermark");

        let grants = Arc::new(
            SessionLeaseGrants::from_watch(account.clone(), NonZeroUsize::new(4).unwrap(), issuing.clone()).unwrap(),
        );
        grants
            .install(grant_scope(&account, SUPERVISOR, SessionLeaseOperation::Seal))
            .expect("supervisor seal grant");
        grants
            .install(grant_scope(&account, SUPERVISOR, SessionLeaseOperation::Open))
            .expect("supervisor open grant");
        grants
            .install(grant_scope(&account, CREATOR, SessionLeaseOperation::Seal))
            .expect("creator seal grant");
        grants
            .install(grant_scope(&account, CREATOR, SessionLeaseOperation::Open))
            .expect("creator open grant");

        let service_xkey = XKey::new();
        let pinned = ServiceXkey::from_public_key(&service_xkey.public_key()).unwrap();
        let writer_config = writer_config(tenant, pinned.clone());
        let creator_config = creator_config(tenant, pinned);
        let server = SessionLeaseServer::bind(
            issuer_client,
            custody,
            registry,
            grants,
            service_xkey,
            AdmissionLimit::default(),
        )
        .await
        .expect("session lease server");
        let stop = shutdown.child_token();
        tasks.spawn(async move {
            server.run(stop).await.expect("lease server");
        });

        Self {
            kms: kms.0,
            monitor: monitor_config,
            writer_nats: cluster.config(&writer).unwrap(),
            creator_nats: cluster.config(&creator).unwrap(),
            writer_config,
            creator_config,
            holder,
            shutdown,
            tasks,
            cluster,
            journals,
        }
    }

    /// Exercise the same monitored attachment as the Gateway. Only errors
    /// from role execution can satisfy a negative handoff assertion.
    pub(super) async fn run_handoff(
        &self,
        team: &async_nats::jetstream::Context,
        storage: SessionStorage,
        assignment: ManagedAssignment<super::super::plan::RecoveryOwners>,
        role: HandoffRole<'_>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        let handoff = self.monitored(team, storage, assignment, role);
        Self::role_result(
            Box::pin(MonitoredSessionWriter::run_preissued_handoff(
                handoff,
                self.shutdown.child_token(),
            ))
            .await,
        )
    }

    pub(super) async fn run_owned_handoff(
        &self,
        team: &async_nats::jetstream::Context,
        storage: SessionStorage,
        assignment: ManagedAssignment<super::super::plan::RecoveryOwners>,
        role: OwnedHandoffRole<'_>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        let handoff = self.monitored(team, storage, assignment, role);
        Self::role_result(
            Box::pin(MonitoredSessionWriter::run_owned_handoff(
                handoff,
                self.shutdown.child_token(),
            ))
            .await,
        )
    }

    pub(super) async fn run_pair(
        &self,
        sender: MonitoredHandoff<'_, super::super::plan::RecoveryOwners>,
        recipient: MonitoredHandoff<'_, super::super::plan::RecoveryOwners>,
    ) -> Result<Option<()>, MonitoredSessionWriterError> {
        MonitoredSessionWriter::run_preissued_handoff_pair(sender, recipient, self.shutdown.child_token()).await
    }

    pub(super) fn monitored<'a, R>(
        &'a self,
        team: &'a async_nats::jetstream::Context,
        storage: SessionStorage,
        assignment: ManagedAssignment<super::super::plan::RecoveryOwners>,
        role: R,
    ) -> MonitoredHandoff<'a, super::super::plan::RecoveryOwners, R> {
        MonitoredHandoff {
            monitor: &self.monitor,
            writer: &self.writer_nats,
            team,
            lease: self.writer_config.clone(),
            storage,
            assignment,
            role,
        }
    }

    /// Monitor, writer NATS, and supervisor lease config for a managed handoff worker.
    pub(super) fn writer_inputs(&self) -> (&NatsConfig, &NatsConfig, SessionLeaseClientConfig) {
        (&self.monitor, &self.writer_nats, self.writer_config.clone())
    }

    fn role_result(
        result: Result<Option<()>, MonitoredSessionWriterError>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        match result {
            Ok(result) => Ok(result),
            Err(MonitoredSessionWriterError::Handoff(error)) => Err(error),
            Err(error) => panic!("monitored handoff failed outside role execution: {error}"),
        }
    }

    /// Connect a managed writer for the fixture's supervisor lease identity.
    pub(super) async fn connect_writer(&self) -> ManagedSessionWriter<WriterWatch> {
        let client = connect_once_with_inbox_prefix(
            &self.monitor,
            self.monitor.auth.clone(),
            WAIT,
            &DottedNatsToken::new("_INBOX.monitor").unwrap(),
        )
        .await
        .expect("writer monitor");
        let watch =
            SessionInvalidationWatch::bind(async_nats::jetstream::new(client), series(self.writer_config.tenant()))
                .await
                .expect("writer watch");
        let mut ready = watch.subscribe();
        let stop = self.shutdown.child_token();
        let task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            watch.run(stop).await.expect("writer watch");
        }));
        caught_up(&mut ready, 0).await;
        let watermark = WriterWatch {
            holder: ready.holder().expect("writer holder"),
            _task: task,
        };
        ManagedSessionWriter::connect(&self.writer_nats, self.writer_config.clone(), watermark)
            .await
            .expect("managed Session writer")
    }

    /// Connect a separate creator lease and return its leased Session fact codec.
    pub(super) async fn creator_codec(&self) -> Arc<ManagedSessionFactCodec<SessionHolderWatermark>> {
        let prefix = self.creator_config.inbox_prefix().expect("creator inbox");
        let creator_client =
            connect_once_with_inbox_prefix(&self.creator_nats, self.creator_nats.auth.clone(), WAIT, &prefix)
                .await
                .expect("creator connect");
        let watch = Arc::new(self.holder.clone());
        let lease = SessionLeaseClient::new(creator_client, SystemClock, self.creator_config.clone(), watch);
        Arc::new(
            LeasedSessionFactCodec::new(lease, self.creator_config.tenant().as_str(), SESSION_EVENTS_STORE)
                .expect("creator leased codec"),
        )
    }

    /// Cancel the issuer and watches, then wait for fixture tasks to exit.
    pub(super) async fn stop(mut self) {
        self.shutdown.cancel();
        tokio::time::timeout(WAIT, async {
            while let Some(result) = self.tasks.join_next().await {
                result.expect("lease fixture task");
            }
        })
        .await
        .expect("lease fixture shutdown");
    }
}

impl Drop for LeaseFixture {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}
