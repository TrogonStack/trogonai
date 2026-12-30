//! Restart the monitored writer on a three-node TLS cluster. The creator and
//! writer obtain separate leases from a SessionLeaseServer backed by fixture
//! key custody. Only the scheduler can approve the retained start command.

mod cluster;
#[path = "../../../../../credential/trogon-secrets-service/tests/support/session_lease_custody.rs"]
mod custody;
mod history;
mod plan;

use std::cell::Cell;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use buffa::Message as _;
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_identity_types::{PrincipalId, PrincipalKind, SubjectPrincipal};
use trogon_key_management::TenantId;
use trogon_model_access::provider_connection::validation::session::{
    ApprovalPermissions, ApprovalRole, AttemptApprovals, StartCommandPins, SupervisedSessionScope,
};
use trogon_nats::{DottedNatsToken, connect_once_with_inbox_prefix};
use trogon_sealing::SeriesId;
use trogon_secrets_client::{
    RuntimeService, ServiceXkey, SessionLeaseClientConfig, SessionLeasePermission, SessionLeaseTimeout,
    TenantAccount as ClientTenantAccount,
};
use trogon_secrets_service::TenantAccount;
use trogon_secrets_service::session_lease_access::{SESSION_EVENTS_STORE, SessionLeaseOperation, SessionLeaseScope};
use trogon_session_store::{SessionKey, SessionStreamProfile};

use super::super::MonitoredSessionWriter;
use cluster::live_cluster;
use history::seed_session_started;
use plan::{managed_material, start_command};

const ACCOUNT: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const WAIT: Duration = Duration::from_secs(15);
const LEASE_WAIT: Duration = Duration::from_secs(5);
const SNAPSHOTS: &str = "SNAPSHOTS";
const SESSION_NAMESPACE: &str = "workspace";
const SESSION_ID: &str = "session-1";
const ATTEMPT_ID: &str = "attempt-1";

fn tenant() -> TenantAccount {
    TenantAccount::parse(ACCOUNT).expect("fixture account")
}

fn tenant_id() -> TenantId {
    TenantId::new(ACCOUNT).expect("tenant")
}

fn series() -> SeriesId {
    format!("{ACCOUNT}.{SESSION_EVENTS_STORE}").parse().expect("series")
}

fn service_principal(id: &str) -> SubjectPrincipal {
    SubjectPrincipal::from_principal(PrincipalKind::Service, &PrincipalId::new(id).unwrap())
}

fn creator_principal() -> SubjectPrincipal {
    service_principal("creator")
}

fn grant_scope(account: &TenantAccount, id: &str, operation: SessionLeaseOperation) -> SessionLeaseScope {
    SessionLeaseScope::from_fields(account.clone(), service_principal(id), operation).unwrap()
}

fn runtime_service(id: &str) -> RuntimeService {
    RuntimeService::new(&RuntimeServiceId::new(id).unwrap()).unwrap()
}

fn client_tenant(account: &TenantAccount) -> ClientTenantAccount {
    ClientTenantAccount::parse(account.as_str()).unwrap()
}

fn writer_config(account: &TenantAccount, service_xkey: ServiceXkey) -> SessionLeaseClientConfig {
    SessionLeaseClientConfig::new(
        client_tenant(account),
        runtime_service("writer"),
        SessionLeasePermission::Writer,
        service_xkey,
    )
    .with_timeout(SessionLeaseTimeout::new(LEASE_WAIT).expect("lease timeout"))
}

fn expiry_ms() -> u64 {
    u64::try_from(
        (SystemTime::now() + Duration::from_secs(3_600))
            .duration_since(UNIX_EPOCH)
            .expect("system clock after unix epoch")
            .as_millis(),
    )
    .expect("expiry fits u64")
}

fn session_key() -> SessionKey {
    SessionKey::new(trogon_nats::NatsToken::new(SESSION_NAMESPACE).unwrap(), SESSION_ID).unwrap()
}

#[tokio::test]
async fn monitored_writer_starts_and_replays_an_approved_attempt_through_live_leases() {
    let live = live_cluster().await;
    let (owners, create, plan_digest, _owners_tx) = managed_material();
    seed_session_started(
        &live.creator,
        live.creator_config.clone(),
        &live.storage,
        owners.clone(),
        &create,
        live.holder.clone(),
    )
    .await;

    let scheduler_grants = ApprovalPermissions::for_role(&live.tenant, ApprovalRole::Scheduler).unwrap();
    let reader_grants = ApprovalPermissions::for_role(&live.tenant, ApprovalRole::ReadOnly).unwrap();
    let scheduler_client = connect_once_with_inbox_prefix(
        &live.scheduler,
        live.scheduler.auth.clone(),
        WAIT,
        &DottedNatsToken::new(scheduler_grants.inbox_prefix()).unwrap(),
    )
    .await
    .expect("scheduler connect");
    let reader_client = connect_once_with_inbox_prefix(
        &live.reader,
        live.reader.auth.clone(),
        WAIT,
        &DottedNatsToken::new(reader_grants.inbox_prefix()).unwrap(),
    )
    .await
    .expect("reader connect");
    let scheduler = AttemptApprovals::open(&async_nats::jetstream::new(scheduler_client), live.tenant.clone())
        .await
        .expect("scheduler approvals");
    let reader = AttemptApprovals::open(&async_nats::jetstream::new(reader_client), live.tenant.clone())
        .await
        .expect("reader approvals");
    let start = start_command(plan_digest);
    let pins = StartCommandPins {
        tenant: live.tenant.clone(),
        key: session_key(),
        attempt: ATTEMPT_ID.into(),
        caller: service_principal("writer"),
        original: start.encode_to_vec(),
    };
    assert!(
        reader.watch_start(pins.clone()).await.is_err(),
        "missing scheduler approval must be refused"
    );
    let revision = scheduler
        .approve_start(&pins, expiry_ms())
        .await
        .expect("scheduler approve start");
    let storage_client = connect_once_with_inbox_prefix(
        &live.storage,
        live.storage.auth.clone(),
        WAIT,
        &DottedNatsToken::new("_INBOX.storage").unwrap(),
    )
    .await
    .expect("storage connect");
    let storage_js = async_nats::jetstream::new(storage_client);
    let profile = SessionStreamProfile::new(
        SESSION_EVENTS_STORE,
        trogon_nats::NatsToken::new(SESSION_NAMESPACE).unwrap(),
        3,
    )
    .expect("session profile");
    let scope = SupervisedSessionScope {
        tenant: live.tenant.clone(),
        key: session_key(),
        caller: service_principal("writer"),
    };

    let stream = storage_js.get_stream(SESSION_EVENTS_STORE).await.expect("Session log");
    assert_eq!(stream.get_info().await.unwrap().state.messages, 1);
    let mut recorded = None;
    for _ in 0..2 {
        let approved = reader
            .watch_start(pins.clone())
            .await
            .expect("authenticated start watch");
        let run = MonitoredSessionWriter::run_until_shutdown(
            &live.monitor,
            &live.writer,
            live.config.clone(),
            CancellationToken::new(),
            |writer| {
                let scope = scope.clone();
                let profile = &profile;
                let storage_js = storage_js.clone();
                let owners = owners.clone();
                async move {
                    let session = writer
                        .open(scope, profile, storage_js, SNAPSHOTS, owners)
                        .await
                        .expect("open Session through monitored writer");
                    let attempt = session.bind_attempt(approved).expect("bind approved start");
                    Ok(attempt.start().await.expect("authenticated attempt start"))
                }
            },
        );
        let started = tokio::time::timeout(WAIT, Box::pin(run))
            .await
            .expect("start deadline")
            .expect("writer")
            .expect("writer completed");
        assert_ne!(started.1, [0; 32]);
        assert_eq!(
            *recorded.get_or_insert(started),
            started,
            "replacement must replay the original position and digest"
        );
        assert_eq!(
            stream.get_info().await.unwrap().state.messages,
            2,
            "one Session and one attempt"
        );
    }
    scheduler.revoke_start(&pins, revision).await.expect("revoke start");
    assert!(reader.watch_start(pins).await.is_err());
    live.stop().await;
}

#[tokio::test]
async fn cancelling_after_the_writer_connects_drops_the_pending_callback() {
    let live = live_cluster().await;
    let shutdown = CancellationToken::new();
    let dropped = CancellationToken::new();
    let (connected, ready) = tokio::sync::oneshot::channel();
    let run = MonitoredSessionWriter::run_until_shutdown(
        &live.monitor,
        &live.writer,
        live.config.clone(),
        shutdown.clone(),
        |writer| async {
            let _writer = writer;
            let _guard = dropped.clone().drop_guard();
            connected.send(()).expect("waiting for connection");
            std::future::pending::<Result<(), _>>().await
        },
    );
    let cancel = async {
        ready.await.expect("writer connected");
        assert!(!dropped.is_cancelled());
        shutdown.cancel();
    };
    let (outcome, ()) = tokio::time::timeout(WAIT, async { tokio::join!(run, cancel) })
        .await
        .expect("bounded cancellation");
    assert!(outcome.expect("orderly shutdown").is_none());
    assert!(dropped.is_cancelled());
    live.stop().await;
}

#[tokio::test]
async fn ready_cancellation_drops_a_simultaneously_resumed_callback() {
    let live = live_cluster().await;
    let shutdown = CancellationToken::new();
    let dropped = CancellationToken::new();
    let effect = Cell::new(false);
    let (parked_tx, parked_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
    let mut run = Box::pin(MonitoredSessionWriter::run_until_shutdown(
        &live.monitor,
        &live.writer,
        live.config.clone(),
        shutdown.clone(),
        {
            let effect = &effect;
            let dropped = dropped.clone();
            move |writer| async move {
                let _writer = writer;
                let _guard = dropped.drop_guard();
                parked_tx.send(()).expect("waiting for park");
                resume_rx.await.expect("resume");
                effect.set(true);
                Ok(())
            }
        },
    ));
    tokio::time::timeout(WAIT, async {
        tokio::select! {
            biased;
            result = parked_rx => result.expect("callback parked"),
            outcome = &mut run => panic!("writer finished before the callback parked: {outcome:?}"),
        }
    })
    .await
    .expect("writer connected");
    assert!(!dropped.is_cancelled());
    assert!(!effect.get());
    // Cancellation and resume become ready together before the pinned task polls again.
    shutdown.cancel();
    resume_tx.send(()).expect("resume callback");
    let outcome = tokio::time::timeout(WAIT, run)
        .await
        .expect("bounded cancellation")
        .expect("orderly shutdown");
    assert!(outcome.is_none());
    assert!(
        !effect.get(),
        "ready cancellation must not deliver a second callback effect"
    );
    assert!(dropped.is_cancelled());
    live.stop().await;
}
