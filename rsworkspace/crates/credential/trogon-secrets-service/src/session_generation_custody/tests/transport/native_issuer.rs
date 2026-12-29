use super::*;
use crate::session_lease_issuer::{
    NativeSessionLeaseIssuer, NativeSessionLeaseIssuerError, SessionLeaseBackendReconciliation,
};
use crate::session_lease_section_wire::{SessionLeaseGrantWire, SessionLeaseSectionWire};
use crate::session_lease_startup::{SessionLeaseStartup, SessionLeaseStartupPolicy};
use std::sync::atomic::AtomicBool;
use tokio::sync::oneshot;
use trogon_key_custody::session_generation::SessionGeneration;
use trogon_secrets_client::SessionLeaseTimeout;
use trogon_std::env::InMemoryEnv;

const PRE_READY_TIMEOUT: Duration = Duration::from_millis(400);

/// Blocks until the test admits backend readiness, then proves the current
/// registry wraps still open under the shared fixture authority.
struct GatedBackend {
    custody: TestCustody,
    admit: Mutex<Option<oneshot::Receiver<()>>>,
    entered: Arc<AtomicBool>,
    retained: tokio::sync::watch::Receiver<()>,
}

impl SessionLeaseBackendReconciliation for GatedBackend {
    type Error = SessionGenerationCustodyError;

    async fn reconcile(&self, generation: &SessionGeneration) -> Result<tokio::sync::watch::Receiver<()>, Self::Error> {
        self.entered.store(true, Ordering::SeqCst);
        let admit = self.admit.lock().expect("admit lock").take();
        if let Some(admit) = admit {
            admit.await.expect("backend admission");
        }
        SessionGenerationCustodyPort::verify(&self.custody, generation.key_ref(), generation.wraps()).await?;
        Ok(self.retained.clone())
    }
}

fn startup_policy(tenant: &TenantAccount) -> SessionLeaseStartupPolicy {
    let wire = SessionLeaseSectionWire {
        enabled: Some(true),
        tenant: Some(tenant.as_str().to_owned()),
        capacity: Some(2),
        boot_file: None,
        grants: vec![
            SessionLeaseGrantWire {
                service: "writer".to_owned(),
                operation: "seal".to_owned(),
            },
            SessionLeaseGrantWire {
                service: "writer".to_owned(),
                operation: "open".to_owned(),
            },
        ],
    };
    match SessionLeaseStartup::from_wire(wire, &InMemoryEnv::new()).expect("policy") {
        SessionLeaseStartup::Enabled(policy) => {
            assert_eq!(policy.capacity(), NonZeroUsize::new(2).unwrap());
            assert_eq!(policy.scopes().len(), 2);
            policy
        }
        SessionLeaseStartup::Disabled => panic!("expected enabled Session lease policy"),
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

#[tokio::test]
async fn native_issuer_catches_up_requires_backend_enforces_policy_and_withdraws() {
    let tenant = TenantAccount::parse(ACCOUNT).expect("fixture account");
    let writer_seal_subject = grant_scope(&tenant, "writer", GrantOperation::Seal).subject();
    let writer_open_subject = grant_scope(&tenant, "writer", GrantOperation::Open).subject();
    let intruder_seal_subject = grant_scope(&tenant, "intruder", GrantOperation::Seal).subject();
    let writer_inbox = format!("_INBOX.{}.service.writer.session-lease", tenant.as_str());
    let intruder_inbox = format!("_INBOX.{}.service.intruder.session-lease", tenant.as_str());
    let series_kv = format!("$KV.SEALING_DATA_KEYS.{}.{}", tenant.as_str(), SESSION_EVENTS_STORE);
    let invalidation_key = format!("$KV.SEALING_KEY_INVALIDATIONS.{tenant}.SESSION_EVENTS");

    let bootstrap = NatsToken::new("bootstrap").unwrap();
    let monitor = NatsToken::new("monitor").unwrap();
    let service = NatsToken::new("service").unwrap();
    let writer = NatsToken::new("writer").unwrap();
    let intruder = NatsToken::new("intruder").unwrap();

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
                    "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS",
                    "$JS.API.STREAM.MSG.GET.KV_SEALING_KEY_INVALIDATIONS",
                    "$JS.API.CONSUMER.CREATE.KV_SEALING_KEY_INVALIDATIONS",
                    "$JS.FC.KV_SEALING_KEY_INVALIDATIONS.>"
                ],
                "subscribe": ["_INBOX.monitor.>"]
            }),
        ),
        (
            service.clone(),
            json!({
                "publish": [
                    "$JS.API.STREAM.INFO.KV_SEALING_DATA_KEYS",
                    "$JS.API.STREAM.MSG.GET.KV_SEALING_DATA_KEYS",
                    series_kv,
                    format!("{writer_inbox}.>"),
                    format!("{intruder_inbox}.>")
                ],
                "subscribe": [
                    format!("{tenant}.sealing.v1.lease.service.*.SESSION_EVENTS.*"),
                    "_INBOX.issuer.>",
                    "_INBOX.issuer-provision.>"
                ]
            }),
        ),
        (
            writer.clone(),
            json!({
                "publish": [writer_seal_subject.clone(), writer_open_subject.clone()],
                "subscribe": [format!("{writer_inbox}.>")]
            }),
        ),
        (
            intruder.clone(),
            json!({
                "publish": [intruder_seal_subject.clone()],
                "subscribe": [format!("{intruder_inbox}.>")]
            }),
        ),
    ])
    .await;

    let bootstrap_config = cluster.config(&bootstrap).expect("bootstrap certificate");
    let bootstrap_client = connect_once(&bootstrap_config, bootstrap_config.auth.clone(), WAIT)
        .await
        .expect("bootstrap connect");
    let bootstrap_js = async_nats::jetstream::new(bootstrap_client);
    let invalidations = bootstrap_js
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

    let boundary = invalidations
        .put(series().to_string(), vec![0xff].into())
        .await
        .unwrap();
    let fixture = fixture();
    install_platform(&fixture);
    let reconcile_custody = fixture.custody.clone();

    let service_config = cluster.config(&service).expect("service certificate");
    let provision_client = connect_once_with_inbox_prefix(
        &service_config,
        service_config.auth.clone(),
        WAIT,
        &trogon_nats::DottedNatsToken::new("_INBOX.issuer-provision").unwrap(),
    )
    .await
    .expect("provision connect");
    let registry = SessionGenerationRegistry::bind(async_nats::jetstream::new(provision_client))
        .await
        .expect("bind registry");
    fixture.custody.initialize(&registry).await.expect("initialize series");

    let issuer_client = connect_once_with_inbox_prefix(
        &service_config,
        service_config.auth.clone(),
        WAIT,
        &trogon_nats::DottedNatsToken::new("_INBOX.issuer").unwrap(),
    )
    .await
    .expect("issuer connect");

    let monitor_config = cluster.config(&monitor).unwrap();
    let monitor_client = connect_once_with_inbox_prefix(
        &monitor_config,
        monitor_config.auth.clone(),
        WAIT,
        &trogon_nats::DottedNatsToken::new("_INBOX.monitor").unwrap(),
    )
    .await
    .expect("monitor connect");
    let issuer_monitor = connect_once_with_inbox_prefix(
        &monitor_config,
        monitor_config.auth.clone(),
        WAIT,
        &trogon_nats::DottedNatsToken::new("_INBOX.monitor").unwrap(),
    )
    .await
    .unwrap();
    let holder_watch = SessionInvalidationWatch::bind(
        async_nats::jetstream::new(monitor_client),
        fixture.custody.series().clone(),
    )
    .await
    .expect("holder watch");
    let mut holding = holder_watch.subscribe();
    let holder_shutdown = CancellationToken::new();
    let holder_task = tokio::spawn(holder_watch.run(holder_shutdown.clone()));
    caught_up(&mut holding, boundary).await;

    let (admit_tx, admit_rx) = oneshot::channel();
    let entered = Arc::new(AtomicBool::new(false));
    let (withdraw, retained) = tokio::sync::watch::channel(());
    let backend = GatedBackend {
        custody: reconcile_custody,
        admit: Mutex::new(Some(admit_rx)),
        entered: Arc::clone(&entered),
        retained,
    };
    let service_xkey = XKey::new();
    let pinned = pinned_service_xkey(&service_xkey);
    let issuer =
        NativeSessionLeaseIssuer::new(startup_policy(&tenant), fixture.custody, service_xkey, backend).expect("issuer");

    let shutdown = CancellationToken::new();
    let (ready_tx, ready_rx) = oneshot::channel();
    let ready = Arc::new(AtomicBool::new(false));
    let ready_flag = Arc::clone(&ready);
    let running = tokio::spawn(issuer.serve_with_ready(
        issuer_client,
        issuer_monitor,
        AdmissionLimit::default(),
        shutdown.clone(),
        move || {
            ready_flag.store(true, Ordering::SeqCst);
            let _ = ready_tx.send(());
        },
    ));

    // serve_with_ready reaches reconcile only after invalidation catch-up.
    tokio::time::timeout(WAIT, async {
        while !entered.load(Ordering::SeqCst) {
            assert!(!ready.load(Ordering::SeqCst), "ready before catch-up");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("issuer never entered backend reconciliation after catch-up");
    assert!(!ready.load(Ordering::SeqCst), "ready before backend admission");

    let writer_nats = connect_scoped(&cluster, &writer, &tenant, "writer").await;
    let early_client = timed_client(
        writer_nats.clone(),
        &tenant,
        "writer",
        SessionLeasePermission::Writer,
        pinned.clone(),
        holding.holder().unwrap(),
        PRE_READY_TIMEOUT,
    );
    assert!(
        matches!(
            LeaseForSeal::lease_for_seal(&early_client, &series(), units(1)).await,
            Err(SessionLeaseError::Timeout | SessionLeaseError::Request)
        ),
        "seal must not succeed before backend readiness"
    );
    assert!(!ready.load(Ordering::SeqCst), "ready before backend admission");

    admit_tx.send(()).expect("admit backend");
    tokio::time::timeout(WAIT, ready_rx)
        .await
        .expect("issuer did not become ready")
        .expect("ready signal");
    assert!(ready.load(Ordering::SeqCst));

    let writer_client = timed_client(
        writer_nats,
        &tenant,
        "writer",
        SessionLeasePermission::Writer,
        pinned.clone(),
        holding.holder().unwrap(),
        WAIT,
    );
    assert_eq!(writer_client.subject_for_seal(), writer_seal_subject);
    assert_eq!(writer_client.subject_for_open(), writer_open_subject);

    let sealed = LeaseForSeal::lease_for_seal(&writer_client, &series(), units(1))
        .await
        .expect("writer seal through native issuer");
    assert_eq!(sealed.key_ref().generation().get(), 1);

    let opened = LeaseForOpen::lease_for_open(&writer_client, sealed.key_ref(), &sealed.wraps)
        .await
        .expect("writer open through exact policy");
    assert_eq!(opened.key_ref(), sealed.key_ref());

    let intruder_nats = connect_scoped(&cluster, &intruder, &tenant, "intruder").await;
    let intruder_client = timed_client(
        intruder_nats,
        &tenant,
        "intruder",
        SessionLeasePermission::Writer,
        pinned.clone(),
        holding.holder().unwrap(),
        WAIT,
    );
    assert!(matches!(
        LeaseForSeal::lease_for_seal(&intruder_client, &series(), units(1)).await,
        Err(SessionLeaseError::Refused(SessionLeaseRefusalReason::NotGranted))
    ));

    assert_eq!(registry.current(&series()).await.unwrap().reserved(), units(1));
    withdraw.send_replace(());
    let stopped = tokio::time::timeout(WAIT, running)
        .await
        .expect("issuer did not stop")
        .expect("issuer task");
    assert!(
        matches!(stopped, Err(NativeSessionLeaseIssuerError::AuthorityLost)),
        "issuer stopped with {stopped:?}"
    );

    let withdrawn = timed_client(
        connect_scoped(&cluster, &writer, &tenant, "writer").await,
        &tenant,
        "writer",
        SessionLeasePermission::Writer,
        pinned,
        holding.holder().unwrap(),
        PRE_READY_TIMEOUT,
    );
    assert!(matches!(
        LeaseForSeal::lease_for_seal(&withdrawn, &series(), units(1)).await,
        Err(SessionLeaseError::Timeout | SessionLeaseError::Request | SessionLeaseError::Refused(_))
    ));

    assert_eq!(registry.current(&series()).await.unwrap().reserved(), units(1));
    holder_shutdown.cancel();
    holder_task.await.unwrap().unwrap();
}
