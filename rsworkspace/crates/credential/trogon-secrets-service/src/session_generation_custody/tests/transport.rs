use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use buffa::{Message as _, MessageField};
use nkeys::XKey;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_decider_runtime::EventId;
use trogon_identity_types::{PrincipalId, PrincipalKind, SubjectPrincipal};
use trogon_key_custody::session_generation::SessionGenerationRegistry;
use trogon_nats::{NatsToken, connect_once, connect_once_with_inbox_prefix};
use trogon_sealing::{LeaseForOpen, LeaseForSeal};
use trogon_secrets_client::{
    RuntimeService, ServiceXkey, SessionInvalidationWatermark, SessionLeaseClient, SessionLeaseClientConfig,
    SessionLeaseError, SessionLeasePermission, SessionLeaseRefusalReason, TenantAccount as ClientTenantAccount,
};
use trogon_session_store::{LeasedSessionFactCodec, SessionFactCodec, SessionKey};
use trogon_std::time::SystemClock;
use trogonai_proto::sealing::v1::{
    DataKeySeriesId, SealSessionLeaseRequest, SealingLeaseRefusal, SealingLeaseReply, SessionLeaseRequest,
    sealing_lease_reply, session_lease_request,
};
use uuid::Uuid;

use crate::session_lease_access::{
    SESSION_EVENTS_STORE, SessionLeaseGrants, SessionLeaseOperation as GrantOperation, SessionLeaseScope,
};
use crate::{AdmissionLimit, TenantAccount};

use super::*;

/// A fixed watermark for isolated tests. A live holder needs a connected watch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FixedSessionInvalidationWatermark(u64);

impl SessionInvalidationWatermark for FixedSessionInvalidationWatermark {
    fn applied_revision(&self, _series: &trogon_sealing::SeriesId) -> Option<u64> {
        Some(self.0)
    }
}

const WAIT: Duration = Duration::from_secs(5);
const EVENT_TYPE: &str = "trogonai.session.sessions.v1alpha1.SessionStarted";
const SESSION_NAMESPACE: &str = "sessions-native";
const SESSION_ID: &str = "session-1";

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

fn session_key() -> SessionKey {
    SessionKey::new(NatsToken::new(SESSION_NAMESPACE).unwrap(), SESSION_ID).unwrap()
}

fn event_id() -> EventId {
    EventId::new(Uuid::from_bytes([0x42; 16]))
}

fn lease_client(
    nats: async_nats::Client,
    tenant: &TenantAccount,
    principal: &str,
    permission: SessionLeasePermission,
    service_xkey: ServiceXkey,
    watermark: u64,
) -> SessionLeaseClient<async_nats::Client, SystemClock, FixedSessionInvalidationWatermark> {
    let config = SessionLeaseClientConfig::new(
        client_tenant(tenant),
        runtime_service(principal),
        permission,
        service_xkey,
    );
    SessionLeaseClient::new(nats, SystemClock, config, FixedSessionInvalidationWatermark(watermark))
}

async fn connect_scoped(
    cluster: &TlsJetStreamCluster,
    identity: &NatsToken,
    tenant: &TenantAccount,
    principal: &str,
) -> async_nats::Client {
    let config = cluster.config(identity).expect("mapped certificate");
    let prefix = trogon_secrets_client::session_lease_inbox_prefix(&client_tenant(tenant), &runtime_service(principal))
        .expect("caller-scoped inbox prefix");
    connect_once_with_inbox_prefix(&config, config.auth.clone(), WAIT, &prefix)
        .await
        .expect("scoped connect")
}

#[tokio::test]
async fn tls_session_lease_transport_scopes_writer_reader_debit_and_refusals() {
    let tenant = TenantAccount::parse(ACCOUNT).expect("fixture account");
    let writer_seal_subject = grant_scope(&tenant, "writer", GrantOperation::Seal).subject();
    let writer_open_subject = grant_scope(&tenant, "writer", GrantOperation::Open).subject();
    let reader_open_subject = grant_scope(&tenant, "reader", GrantOperation::Open).subject();
    let writer_inbox = format!("_INBOX.{}.service.writer.session-lease", tenant.as_str());
    let reader_inbox = format!("_INBOX.{}.service.reader.session-lease", tenant.as_str());
    let series_kv = format!("$KV.SEALING_DATA_KEYS.{}.{}", tenant.as_str(), SESSION_EVENTS_STORE);

    let bootstrap = NatsToken::new("bootstrap").unwrap();
    let service = NatsToken::new("service").unwrap();
    let writer = NatsToken::new("writer").unwrap();
    let reader = NatsToken::new("reader").unwrap();

    let cluster = TlsJetStreamCluster::start(&[
        (
            bootstrap.clone(),
            json!({
                "publish": ["$JS.API.STREAM.CREATE.KV_SEALING_DATA_KEYS"],
                "subscribe": ["_INBOX.>"]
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
                    format!("{reader_inbox}.>")
                ],
                "subscribe": [
                    format!("{tenant}.sealing.v1.lease.service.*.SESSION_EVENTS.*"),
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
    async_nats::jetstream::new(bootstrap_client)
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
    let registry = SessionGenerationRegistry::bind(async_nats::jetstream::new(service_client.clone()))
        .await
        .expect("bind registry");
    let fixture = fixture();
    install_platform(&fixture);
    fixture.custody.initialize(&registry).await.expect("initialize series");

    let grants = Arc::new(SessionLeaseGrants::new(
        tenant.clone(),
        NonZeroUsize::new(4).unwrap(),
        0,
    ));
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
    let server = crate::session_lease_server::SessionLeaseServer::bind(
        service_client,
        fixture.custody.clone(),
        registry.clone(),
        Arc::clone(&grants),
        service_xkey,
        AdmissionLimit::default(),
    )
    .await
    .unwrap();
    let running = tokio::spawn(server.run(shutdown.clone()));

    let writer_nats = connect_scoped(&cluster, &writer, &tenant, "writer").await;
    let writer_prefix =
        trogon_secrets_client::session_lease_inbox_prefix(&client_tenant(&tenant), &runtime_service("writer")).unwrap();
    let minted = writer_nats.new_inbox();
    let suffix = minted.strip_prefix(&format!("{writer_prefix}.")).expect("custom inbox");
    assert!(!suffix.is_empty());

    // A seal arm on an authorized open subject cannot spend a unit. Neither
    // can another series, a malformed request or a reply outside this caller.
    let before = fixture.current.authorize_count();
    let seal = |series: String| {
        SessionLeaseRequest {
            requester_xkey: XKey::new().public_key(),
            operation: Some(session_lease_request::Operation::Seal(Box::new(
                SealSessionLeaseRequest {
                    series_id: MessageField::some(DataKeySeriesId { value: series }),
                    requested_units: 1,
                },
            ))),
        }
        .encode_to_vec()
    };
    let valid = seal(fixture.custody.series().to_string());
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
        (writer_seal_subject.clone(), seal(format!("{tenant}.OTHER_EVENTS"))),
        (writer_seal_subject.clone(), vec![0xff]),
    ] {
        let response = writer_nats.request(subject, body.into()).await.expect("scoped refusal");
        let reply = SealingLeaseReply::decode_from_slice(&response.payload).unwrap();
        assert!(
            matches!(reply.outcome, Some(sealing_lease_reply::Outcome::Refusal(reason)) if reason.reason.as_known()==Some(SealingLeaseRefusal::NotGranted))
        );
    }
    assert_eq!(fixture.current.authorize_count(), before);
    let writer_client = lease_client(
        writer_nats,
        &tenant,
        "writer",
        SessionLeasePermission::Writer,
        pinned.clone(),
        0,
    );
    assert_eq!(writer_client.inbox_prefix().unwrap().as_str(), writer_prefix.as_str());
    assert_eq!(writer_client.subject_for_seal(), writer_seal_subject);
    assert_eq!(writer_client.subject_for_open(), writer_open_subject);

    let reader_nats = connect_scoped(&cluster, &reader, &tenant, "reader").await;
    let reader_client = lease_client(
        reader_nats,
        &tenant,
        "reader",
        SessionLeasePermission::OpenOnly,
        pinned.clone(),
        0,
    );
    assert_eq!(reader_client.subject_for_open(), reader_open_subject);

    let plaintext = vec![0, 1, 2, 3, 0, 255, 254, 128, 42];
    let writer_codec = LeasedSessionFactCodec::new(writer_client.clone(), tenant.as_str(), STREAM).unwrap();
    let envelope = writer_codec
        .seal(&session_key(), event_id(), EVENT_TYPE, &plaintext)
        .await
        .expect("writer seal lease through TLS");
    let after_seal = registry
        .current(fixture.custody.series())
        .await
        .expect("current after seal");
    assert_eq!(
        after_seal.reserved(),
        units(1),
        "exactly one registry debit for the seal"
    );

    let reader_codec = LeasedSessionFactCodec::new(reader_client.clone(), tenant.as_str(), STREAM).unwrap();
    let opened = reader_codec
        .open(&session_key(), event_id(), EVENT_TYPE, &envelope)
        .await
        .expect("open-only reader opens the sealed fact");
    assert_eq!(opened, plaintext);
    assert_eq!(
        registry.current(fixture.custody.series()).await.unwrap().reserved(),
        units(1),
        "open must not debit the registry"
    );

    assert!(matches!(
        LeaseForSeal::lease_for_seal(&reader_client, fixture.custody.series(), units(1)).await,
        Err(SessionLeaseError::PermissionDenied)
    ));

    let stale = lease_client(
        connect_scoped(&cluster, &reader, &tenant, "reader").await,
        &tenant,
        "reader",
        SessionLeasePermission::OpenOnly,
        pinned,
        1,
    );
    assert!(matches!(
        LeaseForOpen::lease_for_open(&stale, after_seal.key_ref(), after_seal.wraps()).await,
        Err(SessionLeaseError::StaleInvalidation)
    ));
    assert_eq!(
        registry.current(fixture.custody.series()).await.unwrap().reserved(),
        units(1),
        "stale open refusal must leave the seal debit unchanged"
    );

    grants.apply_invalidation(1);
    LeaseForOpen::lease_for_open(&stale, after_seal.key_ref(), after_seal.wraps())
        .await
        .expect("issuer caught up");

    grants.withdraw(writer_seal).expect("withdraw writer seal");
    assert!(matches!(
        LeaseForSeal::lease_for_seal(&writer_client, fixture.custody.series(), units(1)).await,
        Err(SessionLeaseError::Refused(SessionLeaseRefusalReason::NotGranted))
    ));
    assert_eq!(
        registry.current(fixture.custody.series()).await.unwrap().reserved(),
        units(1)
    );

    let still_open = LeaseForOpen::lease_for_open(&reader_client, after_seal.key_ref(), after_seal.wraps())
        .await
        .expect("reader open grant survives writer seal withdrawal");
    assert_eq!(still_open.key_ref(), after_seal.key_ref());

    shutdown.cancel();
    running.await.expect("server task").expect("clean shutdown");
}
