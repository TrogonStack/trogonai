use super::*;
use crate::journal_lease_access::JournalLeaseScope;
use crate::journal_lease_issuer::{
    JournalIssuerError, JournalLeaseInventory, NativeJournalLeaseIssuer, RetainedJournalHistory,
};
use crate::{AdmissionLimit, TenantAccount};
use nkeys::XKey;
use serde_json::json;
use std::num::NonZeroUsize;
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_key_custody::journal_invalidation::{JournalInvalidationPublisher, JournalInvalidationWatch};
use trogon_nats::{DottedNatsToken, connect_once_with_inbox_prefix};
use trogon_sealing::{LeaseForOpen, LeaseForSeal};
use trogon_secrets_client::{
    JournalLeaseClient, JournalLeaseClientConfig, JournalLeasePermission, JournalLeaseStore, RuntimeService,
    ServiceXkey,
};
use trogon_std::time::SystemClock;

const WAIT: Duration = Duration::from_secs(10);

struct History {
    series: SeriesId,
    retained: Option<(DataKeyRef, ShareWraps)>,
}

impl RetainedJournalHistory for History {
    type Error = std::io::Error;
    fn series(&self) -> &SeriesId {
        &self.series
    }
    async fn oldest_retained(&self) -> Result<Option<(DataKeyRef, ShareWraps)>, Self::Error> {
        self.retained
            .clone()
            .map(Some)
            .ok_or_else(|| std::io::Error::other("history unavailable"))
    }
}

async fn connect(cluster: &TlsJetStreamCluster, id: &NatsToken, prefix: &str) -> async_nats::Client {
    let cfg = cluster.config(id).unwrap();
    connect_once_with_inbox_prefix(&cfg, cfg.auth.clone(), WAIT, &DottedNatsToken::new(prefix).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn journal_issuer_requires_retained_history_before_ready_and_serves_a_rotated_series() {
    let bootstrap = NatsToken::new("bootstrap").unwrap();
    let issuer = NatsToken::new("issuer").unwrap();
    let monitor = NatsToken::new("monitor").unwrap();
    let holder = NatsToken::new("writer").unwrap();
    let key = XKey::new();
    let config = JournalLeaseClientConfig::new(
        trogon_secrets_client::TenantAccount::parse(ACCOUNT).unwrap(),
        RuntimeService::new(&RuntimeServiceId::new("writer").unwrap()).unwrap(),
        JournalLeaseStore::PrimaryCompletions,
        JournalLeasePermission::Writer,
        ServiceXkey::from_public_key(&key.public_key()).unwrap(),
    );
    let prefix = config.inbox_prefix().unwrap();
    let seal = config.subject_for_seal();
    let open = config.subject_for_open();
    let cluster=TlsJetStreamCluster::start(&[
        (bootstrap.clone(),json!({
            "publish":["$JS.API.INFO","$JS.API.STREAM.CREATE.KV_SEALING_DATA_KEYS","$JS.API.STREAM.CREATE.KV_SEALING_KEY_INVALIDATIONS","$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS"],
            "subscribe":["_INBOX.setup.>"]
        })),
        (issuer.clone(),json!({
            "publish":["$JS.API.STREAM.INFO.KV_SEALING_DATA_KEYS","$JS.API.STREAM.MSG.GET.KV_SEALING_DATA_KEYS",
                "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS",
                format!("$KV.SEALING_DATA_KEYS.{ACCOUNT}.{STREAM}"),
                format!("$KV.SEALING_KEY_INVALIDATIONS.{ACCOUNT}.{STREAM}"),format!("{}.>",prefix.as_str())],
            "subscribe":[format!("{ACCOUNT}.sealing.v1.lease.service.*.{STREAM}.*"),"_INBOX.issuer.>"]
        })),
        (monitor.clone(),json!({
            "publish":["$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS","$JS.API.STREAM.MSG.GET.KV_SEALING_KEY_INVALIDATIONS",
                "$JS.API.CONSUMER.CREATE.KV_SEALING_KEY_INVALIDATIONS","$JS.FC.KV_SEALING_KEY_INVALIDATIONS.>"],
            "subscribe":["_INBOX.monitor.>"]
        })),
        (holder.clone(),json!({"publish":[seal,open],"subscribe":[format!("{}.>",prefix.as_str())]}))
    ]).await;
    let setup = async_nats::jetstream::new(connect(&cluster, &bootstrap, "_INBOX.setup").await);
    setup.create_stream(durable_stream_config()).await.unwrap();
    setup
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "SEALING_KEY_INVALIDATIONS".into(),
            history: 1,
            max_age: Duration::from_secs(3600),
            num_replicas: 3,
            ..Default::default()
        })
        .await
        .unwrap();
    let service = connect(&cluster, &issuer, "_INBOX.issuer").await;
    let js = async_nats::jetstream::new(service.clone());
    let registry = JournalGenerationRegistry::bind(js.clone(), JOURNAL).await.unwrap();
    let fixture = fixture();
    install_platform(&fixture);
    let custody = JournalGenerationCustody::new(
        KeyCustodyTokenSetKeySeries::new(
            fixture.current.clone(),
            fixture.history.clone(),
            fixture.tiers.clone(),
            fixture.admission.clone(),
        ),
        fixture.kms.clone(),
        tenant(),
        series(),
        JOURNAL,
        JournalInvalidationPublisher::bind(js, JOURNAL).await.unwrap(),
    )
    .unwrap();
    custody.initialize(&registry).await.unwrap();
    let first = custody.lease_for_seal(&registry, units(1)).await.unwrap();
    add_customer(&fixture);
    let rotated = custody.lease_for_seal(&registry, units(1)).await.unwrap();
    assert_ne!(first.key_ref(), rotated.key_ref());
    let inventory = || {
        JournalLeaseInventory::new(
            TenantAccount::parse(ACCOUNT).unwrap(),
            JOURNAL,
            NonZeroUsize::new(2).unwrap(),
            [
                JournalLeaseScope::parse(&seal).unwrap(),
                JournalLeaseScope::parse(&open).unwrap(),
            ],
        )
        .unwrap()
    };
    let monitor_client = async || connect(&cluster, &monitor, "_INBOX.monitor").await;
    let shutdown = CancellationToken::new();
    let denied = NativeJournalLeaseIssuer::new(
        inventory(),
        custody.clone(),
        XKey::new(),
        History {
            series: series(),
            retained: None,
        },
    )
    .unwrap();
    let result = tokio::time::timeout(
        WAIT,
        denied.serve(
            service.clone(),
            monitor_client().await,
            AdmissionLimit::default(),
            shutdown.clone(),
            || panic!("unexpected readiness"),
        ),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(JournalIssuerError::Backend(_))), "{result:?}");
    let live = NativeJournalLeaseIssuer::new(
        inventory(),
        custody,
        key,
        History {
            series: series(),
            retained: Some((first.key_ref().clone(), first.wraps.clone())),
        },
    )
    .unwrap();
    let watch = JournalInvalidationWatch::bind(async_nats::jetstream::new(monitor_client().await), JOURNAL, series())
        .await
        .unwrap();
    let mut state = watch.subscribe();
    let (send, ready) = tokio::sync::oneshot::channel();
    let server = live.serve(
        service,
        monitor_client().await,
        AdmissionLimit::default(),
        shutdown.clone(),
        move || send.send(()).unwrap(),
    );
    let operations = async {
        ready.await.unwrap();
        while state.require_ready().is_err() {
            state.changed().await.unwrap();
        }
        let nats = connect(&cluster, &holder, prefix.as_str()).await;
        let client = JournalLeaseClient::new(nats, SystemClock, config, state.holder().unwrap());
        let opened = client.lease_for_open(first.key_ref(), &first.wraps).await.unwrap();
        assert!(opened.data_key.expose_secret() == first.data_key.expose_secret());
        let next = client.lease_for_seal(&series(), units(1)).await.unwrap();
        assert_eq!(next.key_ref(), rotated.key_ref());
        assert_eq!(registry.current(&series()).await.unwrap().reserved(), units(2));
        shutdown.cancel();
    };
    let (served, observed, ()) = tokio::time::timeout(WAIT, async {
        tokio::join!(server, watch.run(shutdown.clone()), operations)
    })
    .await
    .unwrap();
    served.unwrap();
    observed.unwrap();
}
