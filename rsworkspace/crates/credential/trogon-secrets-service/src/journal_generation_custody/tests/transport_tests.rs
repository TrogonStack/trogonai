use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use buffa::{Message as _, MessageField};
use nkeys::XKey;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_identity_types::{PrincipalId, PrincipalKind, SubjectPrincipal};
use trogon_key_custody::journal_generation::{
    JournalGenerationRegistry, JournalStore, PROVIDER_PRIMARY_COMPLETIONS_STREAM, PROVIDER_SENDER_RECOVERIES_STREAM,
};
use trogon_key_custody::journal_invalidation::{JournalInvalidationReceiver, JournalInvalidationWatch};
use trogon_nats::{NatsToken, connect_once, connect_once_with_inbox_prefix};
use trogon_sealing::{LeaseForOpen, LeaseForSeal, SealingUnits};
use trogon_secrets_client::{
    JournalInvalidationWatermark, JournalLeaseClient, JournalLeaseClientConfig, JournalLeaseError,
    JournalLeasePermission, JournalLeaseRefusalReason, JournalLeaseStore, RuntimeService, ServiceXkey,
    TenantAccount as ClientTenantAccount,
};
use trogon_std::time::SystemClock;
use trogonai_proto::sealing::v1::{
    DataKeySeriesId, JournalLeaseRequest, SealJournalLeaseRequest, SealingLeaseRefusal, SealingLeaseReply,
    journal_lease_request, sealing_lease_reply,
};

use crate::broker_token_envelope::KeyCustodyTokenSetKeySeries;
use crate::journal_generation_custody::JournalGenerationCustody;
use crate::journal_lease_access::{JournalLeaseGrants, JournalLeaseOperation as GrantOperation, JournalLeaseScope};
use crate::{AdmissionLimit, TenantAccount};

use super::*;

/// A fixed watermark for isolated tests. A live holder needs a connected watch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FixedJournalInvalidationWatermark(u64);

impl JournalInvalidationWatermark for FixedJournalInvalidationWatermark {
    fn applied_revision(&self, _series: &trogon_sealing::SeriesId) -> Option<u64> {
        Some(self.0)
    }
}

const WAIT: Duration = Duration::from_secs(5);
const JOURNAL: JournalStore = JournalStore::SenderRecoveries;
const JOURNAL_STORE: JournalLeaseStore = JournalLeaseStore::SenderRecoveries;
const JOURNAL_STREAM: &str = PROVIDER_SENDER_RECOVERIES_STREAM;

fn service_principal(id: &str) -> SubjectPrincipal {
    SubjectPrincipal::from_principal(PrincipalKind::Service, &PrincipalId::new(id).unwrap())
}

fn grant_scope(tenant: &TenantAccount, id: &str, operation: GrantOperation) -> JournalLeaseScope {
    JournalLeaseScope::from_fields(tenant.clone(), service_principal(id), JOURNAL, operation).unwrap()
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

fn journal_series() -> trogon_sealing::SeriesId {
    format!("{ACCOUNT}.{JOURNAL_STREAM}").parse().expect("journal series")
}

fn lease_client<W: JournalInvalidationWatermark>(
    nats: async_nats::Client,
    tenant: &TenantAccount,
    principal: &str,
    permission: JournalLeasePermission,
    service_xkey: ServiceXkey,
    watermark: W,
) -> JournalLeaseClient<async_nats::Client, SystemClock, W> {
    let config = JournalLeaseClientConfig::new(
        client_tenant(tenant),
        runtime_service(principal),
        JOURNAL_STORE,
        permission,
        service_xkey,
    );
    JournalLeaseClient::new(nats, SystemClock, config, watermark)
}

async fn connect_scoped(
    cluster: &TlsJetStreamCluster,
    identity: &NatsToken,
    tenant: &TenantAccount,
    principal: &str,
) -> async_nats::Client {
    let config = cluster.config(identity).expect("mapped certificate");
    let prefix = trogon_secrets_client::journal_lease_inbox_prefix(
        &client_tenant(tenant),
        &runtime_service(principal),
        JOURNAL_STORE,
    )
    .expect("caller-scoped journal inbox prefix");
    connect_once_with_inbox_prefix(&config, config.auth.clone(), WAIT, &prefix)
        .await
        .expect("scoped connect")
}

async fn caught_up(rx: &mut JournalInvalidationReceiver, revision: u64) {
    tokio::time::timeout(WAIT, async {
        while !rx.require_ready().is_ok_and(|state| state.applied() >= revision) {
            rx.changed().await.unwrap();
        }
    })
    .await
    .expect("watch caught up");
}

#[tokio::test]
async fn sender_recovery_grants_reject_wrong_routes_and_withdraw_live_access() {
    let tenant = TenantAccount::parse(ACCOUNT).expect("fixture account");
    let writer_seal_subject = grant_scope(&tenant, "writer", GrantOperation::Seal).subject();
    let writer_open_subject = grant_scope(&tenant, "writer", GrantOperation::Open).subject();
    let reader_open_subject = grant_scope(&tenant, "reader", GrantOperation::Open).subject();
    let writer_inbox = format!("_INBOX.{}.service.writer.journal-sender-lease", tenant.as_str());
    let reader_inbox = format!("_INBOX.{}.service.reader.journal-sender-lease", tenant.as_str());
    let series_kv = format!("$KV.SEALING_DATA_KEYS.{}.{}", tenant.as_str(), JOURNAL_STREAM);

    let monitor = NatsToken::new("monitor").unwrap();
    let invalidation_key = format!("$KV.SEALING_KEY_INVALIDATIONS.{tenant}.{JOURNAL_STREAM}");
    let bootstrap = NatsToken::new("bootstrap").unwrap();
    let service = NatsToken::new("service").unwrap();
    let writer = NatsToken::new("writer").unwrap();
    let reader = NatsToken::new("reader").unwrap();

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
                    "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS",
                    invalidation_key,
                    series_kv,
                    format!("{writer_inbox}.>"),
                    format!("{reader_inbox}.>")
                ],
                "subscribe": [
                    format!("{tenant}.sealing.v1.lease.service.*.{JOURNAL_STREAM}.*"),
                    "_INBOX.issuer.>"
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
            reader.clone(),
            json!({
                "publish": [reader_open_subject.clone()],
                "subscribe": [format!("{reader_inbox}.>")]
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

    let service_config = cluster.config(&service).expect("service certificate");
    let service_client = connect_once_with_inbox_prefix(
        &service_config,
        service_config.auth.clone(),
        WAIT,
        &trogon_nats::DottedNatsToken::new("_INBOX.issuer").unwrap(),
    )
    .await
    .expect("service connect");
    let registry = JournalGenerationRegistry::bind(async_nats::jetstream::new(service_client.clone()), JOURNAL)
        .await
        .expect("bind journal registry");
    let fixture = fixture();
    let platform = install_platform(&fixture);
    let publisher = trogon_key_custody::journal_invalidation::JournalInvalidationPublisher::bind(
        async_nats::jetstream::new(service_client.clone()),
        JOURNAL,
    )
    .await
    .expect("issuer binds the protected invalidation store");
    let custody = JournalGenerationCustody::new(
        KeyCustodyTokenSetKeySeries::new(
            fixture.current.clone(),
            fixture.history.clone(),
            fixture.tiers.clone(),
            fixture.admission.clone(),
        ),
        fixture.kms.clone(),
        super::tenant(),
        journal_series(),
        JOURNAL,
        publisher,
    )
    .unwrap();
    custody.initialize(&registry).await.expect("initialize journal series");

    let config = cluster.config(&monitor).unwrap();
    let connect_watch = async || {
        let client = connect_once_with_inbox_prefix(
            &config,
            config.auth.clone(),
            WAIT,
            &trogon_nats::DottedNatsToken::new("_INBOX.monitor").unwrap(),
        )
        .await
        .unwrap();
        let watch =
            JournalInvalidationWatch::bind(async_nats::jetstream::new(client), JOURNAL, custody.series().clone())
                .await
                .unwrap();
        let mut rx = watch.subscribe();
        assert!(rx.holder().is_err());
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(watch.run(shutdown.clone()));
        caught_up(&mut rx, 0).await;
        (rx, shutdown, task)
    };
    let (mut issuing, stop_issuer, issuer_task) = connect_watch().await;
    let (mut holding, stop_holder, holder_task) = connect_watch().await;
    let (authority, backend) = tokio::sync::watch::channel(());
    let grants = Arc::new(
        JournalLeaseGrants::from_watch(
            tenant.clone(),
            JOURNAL,
            NonZeroUsize::new(4).unwrap(),
            issuing.clone(),
            backend,
        )
        .unwrap(),
    );
    let writer_seal = grants
        .install(grant_scope(&tenant, "writer", GrantOperation::Seal))
        .expect("writer seal grant");
    grants
        .install(grant_scope(&tenant, "writer", GrantOperation::Open))
        .expect("writer open grant");
    grants
        .install(grant_scope(&tenant, "reader", GrantOperation::Open))
        .expect("reader open grant");

    let service_xkey = XKey::new();
    let pinned = pinned_service_xkey(&service_xkey);
    let shutdown = CancellationToken::new();
    let server = crate::journal_lease_server::JournalLeaseServer::bind(
        service_client,
        custody.clone(),
        registry.clone(),
        Arc::clone(&grants),
        service_xkey,
        AdmissionLimit::default(),
    )
    .await
    .unwrap();
    let running = tokio::spawn(server.run(shutdown.clone()));

    let writer_nats = connect_scoped(&cluster, &writer, &tenant, "writer").await;
    let writer_prefix = trogon_secrets_client::journal_lease_inbox_prefix(
        &client_tenant(&tenant),
        &runtime_service("writer"),
        JOURNAL_STORE,
    )
    .unwrap();
    let minted = writer_nats.new_inbox();
    let suffix = minted.strip_prefix(&format!("{writer_prefix}.")).expect("custom inbox");
    assert!(!suffix.is_empty());

    // A seal arm on an authorized open subject cannot spend a unit. Neither
    // can a sibling journal, SESSION_EVENTS, a malformed request, or a reply
    // outside this caller. Cross-store charging must remain impossible.
    let before = fixture.current.authorize_count();
    let seal = |series: String| {
        JournalLeaseRequest {
            requester_xkey: XKey::new().public_key(),
            operation: Some(journal_lease_request::Operation::Seal(Box::new(
                SealJournalLeaseRequest {
                    series_id: MessageField::some(DataKeySeriesId { value: series }),
                    requested_units: 1,
                },
            ))),
        }
        .encode_to_vec()
    };
    let valid = seal(custody.series().to_string());
    writer_nats
        .publish_with_reply(
            writer_seal_subject.clone(),
            format!("{reader_inbox}.foreign"),
            valid.clone().into(),
        )
        .await
        .unwrap();
    for (subject, body) in [
        (writer_open_subject.clone(), valid),
        (
            writer_seal_subject.clone(),
            seal(format!("{tenant}.{PROVIDER_PRIMARY_COMPLETIONS_STREAM}")),
        ),
        (writer_seal_subject.clone(), seal(format!("{tenant}.SESSION_EVENTS"))),
        (writer_seal_subject.clone(), vec![0xff]),
    ] {
        let response = writer_nats.request(subject, body.into()).await.expect("scoped refusal");
        let reply = SealingLeaseReply::decode_from_slice(&response.payload).unwrap();
        assert!(
            matches!(reply.outcome, Some(sealing_lease_reply::Outcome::Refusal(reason)) if reason.reason.as_known()==Some(SealingLeaseRefusal::NotGranted))
        );
    }
    assert_eq!(fixture.current.authorize_count(), before);
    assert_eq!(
        registry.current(custody.series()).await.unwrap().reserved(),
        SealingUnits::ZERO,
        "cross-store and malformed seal arms must not debit the journal registry"
    );

    let writer_client = lease_client(
        writer_nats,
        &tenant,
        "writer",
        JournalLeasePermission::Writer,
        pinned.clone(),
        holding.holder().unwrap(),
    );
    assert_eq!(writer_client.inbox_prefix().unwrap().as_str(), writer_prefix.as_str());
    assert_eq!(writer_client.subject_for_seal(), writer_seal_subject);
    assert_eq!(writer_client.subject_for_open(), writer_open_subject);
    assert_eq!(writer_client.series(), *custody.series());

    let reader_nats = connect_scoped(&cluster, &reader, &tenant, "reader").await;
    let reader_client = lease_client(
        reader_nats,
        &tenant,
        "reader",
        JournalLeasePermission::OpenOnly,
        pinned.clone(),
        holding.holder().unwrap(),
    );
    assert_eq!(reader_client.subject_for_open(), reader_open_subject);

    let sealed = LeaseForSeal::lease_for_seal(&writer_client, custody.series(), units(1))
        .await
        .expect("writer seal lease through TLS");
    let after_seal = registry.current(custody.series()).await.expect("current after seal");
    assert_eq!(
        after_seal.reserved(),
        units(1),
        "exactly one registry debit for the journal seal CAS"
    );
    assert_eq!(sealed.key_ref(), after_seal.key_ref());
    assert_eq!(&sealed.wraps, after_seal.wraps());

    let opened = LeaseForOpen::lease_for_open(&reader_client, after_seal.key_ref(), after_seal.wraps())
        .await
        .expect("open-only reader opens the sealed journal generation");
    assert_eq!(opened.key_ref(), after_seal.key_ref());
    assert!(sealed.data_key.expose_secret() == opened.data_key.expose_secret());
    assert_eq!(
        registry.current(custody.series()).await.unwrap().reserved(),
        units(1),
        "open must not debit the journal registry"
    );

    assert!(matches!(
        LeaseForSeal::lease_for_seal(&reader_client, custody.series(), units(1)).await,
        Err(JournalLeaseError::PermissionDenied)
    ));

    let stale = lease_client(
        connect_scoped(&cluster, &reader, &tenant, "reader").await,
        &tenant,
        "reader",
        JournalLeasePermission::OpenOnly,
        pinned,
        FixedJournalInvalidationWatermark(1),
    );
    assert!(matches!(
        LeaseForOpen::lease_for_open(&stale, after_seal.key_ref(), after_seal.wraps()).await,
        Err(JournalLeaseError::StaleInvalidation)
    ));
    assert_eq!(
        registry.current(custody.series()).await.unwrap().reserved(),
        units(1),
        "stale open refusal must leave the seal debit unchanged"
    );

    let in_flight = grants
        .retain(
            &grant_scope(&tenant, "writer", GrantOperation::Seal),
            std::time::Instant::now() + WAIT,
        )
        .unwrap();
    let revision = invalidations
        .put(custody.series().to_string(), vec![0xff].into())
        .await
        .unwrap();
    caught_up(&mut issuing, revision).await;
    caught_up(&mut holding, revision).await;
    assert!(in_flight.require_live().is_err());
    LeaseForOpen::lease_for_open(&stale, after_seal.key_ref(), after_seal.wraps())
        .await
        .expect("issuer caught up");

    grants.withdraw(writer_seal).expect("withdraw writer seal");
    assert!(matches!(
        LeaseForSeal::lease_for_seal(&writer_client, custody.series(), units(1)).await,
        Err(JournalLeaseError::Refused(JournalLeaseRefusalReason::NotGranted))
    ));
    assert_eq!(registry.current(custody.series()).await.unwrap().reserved(), units(1));

    let still_open = LeaseForOpen::lease_for_open(&reader_client, after_seal.key_ref(), after_seal.wraps())
        .await
        .expect("reader open grant survives writer seal withdrawal");
    assert_eq!(still_open.key_ref(), after_seal.key_ref());

    // A mandatory custody denial must reach both monitors even if the
    // invalidation wins the race against delivery of the refusal.
    let pending = grants
        .retain(
            &grant_scope(&tenant, "reader", GrantOperation::Open),
            std::time::Instant::now() + WAIT,
        )
        .unwrap();
    fixture.admission.pause(&platform);
    assert!(
        LeaseForOpen::lease_for_open(&reader_client, after_seal.key_ref(), after_seal.wraps())
            .await
            .is_err()
    );
    caught_up(&mut issuing, revision + 1).await;
    caught_up(&mut holding, revision + 1).await;
    assert!(pending.require_live().is_err());
    assert_eq!(registry.current(custody.series()).await.unwrap().reserved(), units(1));

    stop_issuer.cancel();
    issuer_task.await.unwrap().unwrap();
    assert!(matches!(
        LeaseForOpen::lease_for_open(&reader_client, after_seal.key_ref(), after_seal.wraps()).await,
        Err(JournalLeaseError::Refused(JournalLeaseRefusalReason::NotGranted))
    ));
    stop_holder.cancel();
    holder_task.await.unwrap().unwrap();
    assert!(matches!(
        LeaseForOpen::lease_for_open(&reader_client, after_seal.key_ref(), after_seal.wraps()).await,
        Err(JournalLeaseError::WatchUnavailable)
    ));
    drop(authority);
    shutdown.cancel();
    running.await.expect("server task").expect("clean shutdown");
}
