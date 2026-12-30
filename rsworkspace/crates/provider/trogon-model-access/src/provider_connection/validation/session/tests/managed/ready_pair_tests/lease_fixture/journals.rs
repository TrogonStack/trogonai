//! Serve the real journal lease protocol on the Session fixture's TLS cluster.
//! Only the wrapping backend and the operator's grant inventory are fixtures.
use super::super::broker::{Broker, JournalRole};
use super::*;
use crate::provider_connection::monitored_journal::{HandoffJournalConnections, HandoffJournals, JournalConnections};
use crate::provider_connection::validation::session::OldestRetainedJournalGenerationReader as Reader;
use async_nats::jetstream::{self, Context};
use trogon_key_custody::journal_generation::{JournalGenerationRegistry, JournalStore};
use trogon_key_custody::journal_invalidation::JournalInvalidationPublisher;
use trogon_secrets_client::{JournalLeaseClientConfig, JournalLeasePermission, JournalLeaseStore};
use trogon_secrets_service::journal_generation_custody::JournalGenerationCustody;
use trogon_secrets_service::journal_lease_access::JournalLeaseScope;
use trogon_secrets_service::journal_lease_issuer::{
    JournalLeaseInventory, JournalLeaseIssuerConnections, NativeJournalLeaseIssuer, NativeJournalLeaseIssuers,
};

const PRIMARY: JournalStore = JournalStore::PrimaryCompletions;
const RECOVERY: JournalStore = JournalStore::SenderRecoveries;

/// Holder watches in `MonitoredJournal` connect under this inbox prefix.
const HOLDER_MONITOR_INBOX: &str = "_INBOX.monitor";
/// Primary journal issuer watch inbox from journal lease boot.
const PRIMARY_ISSUER_MONITOR_INBOX: &str = "_INBOX.journal.primary.monitor";
/// Recovery journal issuer watch inbox from journal lease boot.
const RECOVERY_ISSUER_MONITOR_INBOX: &str = "_INBOX.journal.recovery.monitor";

const LEAD_MONITOR: &str = "lead-monitor";
const REVIEW_MONITOR: &str = "review-monitor";
const RECONNECT_MONITOR: &str = "reconnect-monitor";
const PRIMARY_ISSUER_MONITOR: &str = "primary-monitor";
const RECOVERY_ISSUER_MONITOR: &str = "recovery-monitor";

pub(super) struct JournalIdentities {
    primary: XKey,
    recovery: XKey,
    sender: JournalLeaseClientConfig,
    recipient: JournalLeaseClientConfig,
    reconnect: JournalLeaseClientConfig,
}

fn id(name: &str) -> NatsToken {
    NatsToken::new(name).unwrap()
}

/// Read-only invalidation-watch ACL: stream inspect, leader reads, ordered
/// consumers, flow control, and the connection's actual reply inbox.
pub(super) fn invalidation_monitor_permissions(inbox_prefix: &str) -> serde_json::Value {
    json!({
        "publish": [
            "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS",
            "$JS.API.STREAM.MSG.GET.KV_SEALING_KEY_INVALIDATIONS",
            "$JS.API.CONSUMER.CREATE.KV_SEALING_KEY_INVALIDATIONS",
            "$JS.FC.KV_SEALING_KEY_INVALIDATIONS.>"
        ],
        "subscribe": [format!("{inbox_prefix}.>")]
    })
}

fn issuer_monitor(store: JournalStore) -> (&'static str, &'static str) {
    match store {
        PRIMARY => (PRIMARY_ISSUER_MONITOR, PRIMARY_ISSUER_MONITOR_INBOX),
        RECOVERY => (RECOVERY_ISSUER_MONITOR, RECOVERY_ISSUER_MONITOR_INBOX),
    }
}

impl JournalIdentities {
    pub(super) fn new(tenant: &ClientTenantAccount) -> Self {
        let primary = XKey::new();
        let recovery = XKey::new();
        let grant = |service, store, key: &XKey| {
            JournalLeaseClientConfig::new(
                tenant.clone(),
                runtime_service(service),
                store,
                JournalLeasePermission::Writer,
                ServiceXkey::from_public_key(&key.public_key()).unwrap(),
            )
        };
        Self {
            sender: grant("quinn", JournalLeaseStore::PrimaryCompletions, &primary),
            recipient: grant("remy", JournalLeaseStore::PrimaryCompletions, &primary),
            reconnect: grant("quinn", JournalLeaseStore::SenderRecoveries, &recovery),
            primary,
            recovery,
        }
    }

    fn holders(&self, store: JournalStore) -> impl Iterator<Item = &JournalLeaseClientConfig> {
        [&self.sender, &self.recipient, &self.reconnect]
            .into_iter()
            .filter(move |config| config.store().as_str() == store.as_str())
    }

    pub(super) fn permissions(&self) -> Vec<(NatsToken, serde_json::Value)> {
        let tenant = self.sender.tenant().as_str();
        let mut roles = Vec::new();
        for store in [PRIMARY, RECOVERY] {
            let name = store.as_str();
            let mut publish = vec![
                "$JS.API.STREAM.INFO.KV_SEALING_DATA_KEYS".to_owned(),
                "$JS.API.STREAM.MSG.GET.KV_SEALING_DATA_KEYS".to_owned(),
                "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS".to_owned(),
                format!("$KV.SEALING_DATA_KEYS.{tenant}.{name}"),
                format!("$KV.SEALING_KEY_INVALIDATIONS.{tenant}.{name}"),
            ];
            for holder in self.holders(store) {
                publish.push(format!("{}.>", holder.inbox_prefix().unwrap().as_str()));
            }
            roles.push((
                id(name),
                json!({
                    "publish": publish,
                    "subscribe": [format!("{tenant}.sealing.v1.lease.service.*.{name}.*"),format!("_INBOX.{name}.>")]
                }),
            ));
        }
        for (name, holder) in [
            ("lead", &self.sender),
            ("review", &self.recipient),
            ("reconnect", &self.reconnect),
        ] {
            roles.push((
                id(name),
                json!({
                    "publish": [holder.subject_for_seal(), holder.subject_for_open()],
                    "subscribe": [format!("{}.>", holder.inbox_prefix().unwrap().as_str())]
                }),
            ));
        }
        for (name, inbox) in [
            (LEAD_MONITOR, HOLDER_MONITOR_INBOX),
            (REVIEW_MONITOR, HOLDER_MONITOR_INBOX),
            (RECONNECT_MONITOR, HOLDER_MONITOR_INBOX),
            (PRIMARY_ISSUER_MONITOR, PRIMARY_ISSUER_MONITOR_INBOX),
            (RECOVERY_ISSUER_MONITOR, RECOVERY_ISSUER_MONITOR_INBOX),
        ] {
            roles.push((id(name), invalidation_monitor_permissions(inbox)));
        }
        roles
    }
}

struct Evidence {
    registry: JournalGenerationRegistry,
    reader: Reader,
}

impl Evidence {
    async fn verify(self, js: &Context, rejected_seals: u64) {
        let current = self.registry.current(self.reader.series()).await.unwrap();
        let stream = js.get_stream(self.reader.stream_name()).await.unwrap();
        let messages = stream.get_info().await.unwrap().state.messages;
        assert_eq!(
            current.reserved().get(),
            messages + rejected_seals,
            "one debit per seal, including failed appends"
        );
        let first = self.reader.oldest_retained().await.unwrap();
        if messages == 0 {
            assert!(first.is_none());
        } else {
            let first = first.unwrap();
            assert_eq!(first.key_ref(), current.key_ref());
            assert_eq!(first.wraps(), current.wraps());
        }
    }
}

struct PreparedJournal {
    issuer: NativeJournalLeaseIssuer<
        KeyCustodyTokenSetKeySeries<FakeCurrent, FakeHistory, FakeTiers, FixtureAdmission>,
        SharedKms,
        Reader,
    >,
    connections: JournalLeaseIssuerConnections,
    evidence: Evidence,
}

impl LeaseFixture {
    async fn prepare_journal(&self, js: &Context, store: JournalStore) -> PreparedJournal {
        let tenant = self.journals.sender.tenant();
        let name = store.as_str();
        let series: SeriesId = format!("{tenant}.{name}").parse().unwrap();
        let current = FakeCurrent::default();
        let history = FakeHistory {
            entries: current.entries.clone(),
        };
        let tiers = FakeTiers::default();
        let admission = FixtureAdmission::default();
        let kms = SharedKms(Arc::new(InMemoryKeyManagement::default()));
        install_platform(&tenant_id(tenant), &history, &tiers, &admission, &kms);
        let config = self.cluster.config(&id(name)).unwrap();
        let client = connect_once_with_inbox_prefix(
            &config,
            config.auth.clone(),
            WAIT,
            &DottedNatsToken::new(format!("_INBOX.{name}")).unwrap(),
        )
        .await
        .unwrap();
        let context = jetstream::new(client.clone());
        let registry = JournalGenerationRegistry::bind(context.clone(), store).await.unwrap();
        let custody = JournalGenerationCustody::new(
            KeyCustodyTokenSetKeySeries::new(current, history, tiers, admission),
            kms,
            tenant_id(tenant),
            series.clone(),
            store,
            JournalInvalidationPublisher::bind(context, store).await.unwrap(),
        )
        .unwrap();
        custody.initialize(&registry).await.unwrap();
        let scopes = self
            .journals
            .holders(store)
            .flat_map(|holder| [holder.subject_for_seal(), holder.subject_for_open()])
            .map(|subject| JournalLeaseScope::parse(&subject).unwrap());
        let inventory =
            JournalLeaseInventory::new(service_tenant(tenant), store, NonZeroUsize::new(4).unwrap(), scopes).unwrap();
        let key = match store {
            PRIMARY => &self.journals.primary,
            RECOVERY => &self.journals.recovery,
        };
        let (monitor_name, monitor_inbox) = issuer_monitor(store);
        let monitor_config = self.cluster.config(&id(monitor_name)).unwrap();
        let monitor = connect_once_with_inbox_prefix(
            &monitor_config,
            monitor_config.auth.clone(),
            WAIT,
            &DottedNatsToken::new(monitor_inbox).unwrap(),
        )
        .await
        .unwrap();
        let history = Reader::open(js.clone(), series.clone()).await.unwrap();
        let issuer = NativeJournalLeaseIssuer::new(inventory, custody, key.clone(), history).unwrap();
        PreparedJournal {
            issuer,
            connections: JournalLeaseIssuerConnections { issue: client, monitor },
            evidence: Evidence {
                registry,
                reader: Reader::open(js.clone(), series).await.unwrap(),
            },
        }
    }

    /// Serve the issuers and lend unbound journal connections so the caller can
    /// install holder watches once. Evidence checks and issuer shutdown stay here.
    pub(in super::super) async fn with_journal_connections(
        &self,
        broker: &Broker,
        loses_worker: bool,
        run: impl AsyncFnOnce(HandoffJournalConnections<'_>) -> (),
    ) {
        let mut tasks = tokio::task::JoinSet::new();
        let stop = self.shutdown.child_token();
        let primary_history = broker.journal_context(JournalRole::CompletionReader).await;
        let recovery_history = broker.journal_context(JournalRole::RecoveryReader).await;
        let primary = Box::pin(self.prepare_journal(&primary_history, PRIMARY)).await;
        let recovery = Box::pin(self.prepare_journal(&recovery_history, RECOVERY)).await;
        let issuers = NativeJournalLeaseIssuers::new(primary.issuer, recovery.issuer).unwrap();
        let (ready, started) = tokio::sync::oneshot::channel();
        let shutdown = stop.child_token();
        tasks.spawn(async move {
            issuers
                .serve(
                    primary.connections,
                    recovery.connections,
                    AdmissionLimit::default(),
                    shutdown,
                    move || ready.send(()).unwrap(),
                )
                .await
                .unwrap();
        });
        tokio::time::timeout(WAIT, started).await.unwrap().unwrap();
        let lead = self.cluster.config(&id("lead")).unwrap();
        let reviewer = self.cluster.config(&id("review")).unwrap();
        let reconnect = self.cluster.config(&id("reconnect")).unwrap();
        let lead_monitor = self.cluster.config(&id(LEAD_MONITOR)).unwrap();
        let review_monitor = self.cluster.config(&id(REVIEW_MONITOR)).unwrap();
        let reconnect_monitor = self.cluster.config(&id(RECONNECT_MONITOR)).unwrap();
        let sender_data = broker.journal_context(JournalRole::Sender).await;
        let recipient_data = broker.journal_context(JournalRole::Recipient).await;
        let recovery_data = broker.journal_context(JournalRole::Recovery).await;
        let connections = |storage, monitor, workload, lease| JournalConnections {
            storage,
            monitor,
            workload,
            lease,
        };
        let pair = HandoffJournalConnections {
            sender: connections(&sender_data, &lead_monitor, &lead, self.journals.sender.clone()),
            recipient: connections(
                &recipient_data,
                &review_monitor,
                &reviewer,
                self.journals.recipient.clone(),
            ),
            recovery: connections(
                &recovery_data,
                &reconnect_monitor,
                &reconnect,
                self.journals.reconnect.clone(),
            ),
        };
        run(pair).await;
        primary.evidence.verify(&primary_history, 0).await;
        // The worker-loss test deliberately seals a conflicting second record before the CAS fails.
        recovery
            .evidence
            .verify(&recovery_history, u64::from(loses_worker))
            .await;
        assert!(
            tasks.try_join_next().is_none(),
            "journal authority stopped during handoff"
        );
        stop.cancel();
        tokio::time::timeout(WAIT, tasks.join_all()).await.unwrap();
    }

    pub(in super::super) async fn with_journals<F: Future<Output = ()>>(
        &self,
        broker: &Broker,
        loses_worker: bool,
        run: impl FnOnce(HandoffJournals) -> F,
    ) {
        let tenant = self.journals.sender.tenant().clone();
        let shutdown = self.shutdown.child_token();
        self.with_journal_connections(broker, loses_worker, async move |pair| {
            Box::pin(pair.run(tenant, shutdown, run))
                .await
                .unwrap()
                .expect("confirmed journal operation");
        })
        .await;
    }

    /// Give each replacement a new holder with a fresh watch, including when
    /// the caller injects withdrawal while opening the retained record.
    pub(in super::super) async fn with_recovery<T, F: Future<Output = T>>(
        &self,
        run: impl FnOnce(crate::provider_connection::monitored_journal::MonitoredJournalLeaseClient) -> F,
    ) -> T {
        let monitor = self.cluster.config(&id(RECONNECT_MONITOR)).unwrap();
        let workload = self.cluster.config(&id("reconnect")).unwrap();
        let (send, receive) = tokio::sync::oneshot::channel();
        crate::provider_connection::monitored_journal::MonitoredJournal::run(
            &monitor,
            &workload,
            self.journals.reconnect.clone(),
            self.shutdown.child_token(),
            move |client| async move {
                assert!(send.send(run(client).await).is_ok());
                Ok(())
            },
        )
        .await
        .unwrap();
        receive.await.expect("recovery monitor stopped")
    }
}
