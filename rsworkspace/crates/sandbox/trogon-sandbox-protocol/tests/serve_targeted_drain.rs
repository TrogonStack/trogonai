//! A worker that tears its provider down on shutdown first drains the targeted assignments still being answered,
//! against a real `nats-server`.

mod nats_common;

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    DispatchAttemptId, DispatchTarget, LeaseEpoch, LeaseId, ProviderCleanupRequest, ProviderCleanupResponse,
    ProviderDispatchPayload, ProviderDispatchReply, ProviderKind, ProviderLease, TenantId, WorkerId,
};
use trogon_sandbox_protocol::{AttemptLedger, AttemptLedgerError, TargetedHost, serve_targeted, subjects};

const WORKER: &str = "drain-worker";
const WAIT: Duration = Duration::from_secs(10);

/// A host whose dispatch is held until the test lets it finish, and which records whether a held dispatch was
/// abandoned before it finished.
struct HeldHost {
    ledger: Arc<AttemptLedger>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    finished: Arc<AtomicBool>,
}

#[async_trait]
impl TargetedHost for HeldHost {
    const PROVIDER: ProviderKind = ProviderKind::Vercel;
    type Error = AttemptLedgerError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        Some(&self.ledger)
    }

    async fn dispatch(&self, _payload: ProviderDispatchPayload) -> Result<ProviderLease, AttemptLedgerError> {
        self.entered.notify_one();
        self.release.notified().await;
        self.finished.store(true, Ordering::SeqCst);
        Err(AttemptLedgerError::Locked)
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, _tenant: &TenantId) -> ProviderCleanupResponse {
        ProviderCleanupResponse::Failed {
            identity: request.identity.clone(),
            message: "unused".to_owned(),
        }
    }
}

struct Rig {
    _server: nats_common::Server,
    _directory: tempfile::TempDir,
    client: async_nats::Client,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    finished: Arc<AtomicBool>,
    cancel: CancellationToken,
}

impl Rig {
    async fn serving() -> Result<(Self, trogon_sandbox_protocol::TargetedServing), Box<dyn Error>> {
        let (server, client) = nats_common::start_nats().await?;
        let directory = tempfile::tempdir()?;
        let ledger = Arc::new(AttemptLedger::open(
            directory.path().join("ledger.sqlite3"),
            ProviderKind::Vercel,
            Some(WorkerId::new(WORKER)?),
        )?);
        let (entered, release, finished) = (Arc::new(Notify::new()), Arc::new(Notify::new()), Arc::default());
        let host = HeldHost {
            ledger,
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            finished: Arc::clone(&finished),
        };
        let cancel = CancellationToken::new();
        let serving = serve_targeted(&client, host, &cancel).await?;
        trogon_nats::test_support::confirm_subscribed(&client).await?;
        let rig = Self {
            _server: server,
            _directory: directory,
            client,
            entered,
            release,
            finished,
            cancel,
        };
        Ok((rig, serving))
    }

    /// Sends a dispatch and returns once the host is answering it, with the reply still to come.
    async fn dispatch_held(&self) -> Result<tokio::task::JoinHandle<Option<Vec<u8>>>, Box<dyn Error>> {
        let payload = ProviderDispatchPayload {
            lease_id: LeaseId::new("lease-1"),
            request: serde_json::from_value(json!({
                "tenant": "t",
                "provider_pref": ["vercel"],
                "spec": {
                    "image": {"kind": "registry", "reference": {"registry": "", "repository": "sandbox-agent"}},
                    "workspace": {"empty": {}},
                    "cpu_seconds": 10,
                    "memory_mib": 512,
                    "env": {},
                },
                "ttl_seconds": 600,
                "idempotency_key": "k",
            }))?,
            correlation_id: None,
            resolved_drives: Vec::new(),
            target: Some(DispatchTarget {
                worker_id: WorkerId::new(WORKER)?,
                attempt_id: DispatchAttemptId::new("attempt-a")?,
                epoch: Some(LeaseEpoch::new(1)?),
            }),
        };
        let subject = subjects::worker_dispatch(ProviderKind::Vercel, &WorkerId::new(WORKER)?);
        let (client, body) = (self.client.clone(), serde_json::to_vec(&payload)?);
        let reply = tokio::spawn(async move {
            client
                .request(subject, body.into())
                .await
                .ok()
                .map(|message| message.payload.to_vec())
        });
        tokio::time::timeout(WAIT, self.entered.notified()).await?;
        Ok(reply)
    }
}

#[tokio::test]
async fn drain_waits_for_a_dispatch_still_being_answered_and_its_reply_is_sent() -> Result<(), Box<dyn Error>> {
    let (rig, serving) = Rig::serving().await?;
    let reply = rig.dispatch_held().await?;
    rig.cancel.cancel();

    let mut drain = tokio::spawn(serving.drain(WAIT));
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut drain)
            .await
            .is_err(),
        "drain returned while the dispatch was still being answered"
    );
    rig.release.notify_one();
    tokio::time::timeout(WAIT, drain).await??;

    assert!(rig.finished.load(Ordering::SeqCst));
    let body = tokio::time::timeout(WAIT, reply).await??.ok_or("no reply")?;
    let reply: ProviderDispatchReply = serde_json::from_slice(&body)?;
    assert!(!matches!(reply, ProviderDispatchReply::Granted(_)), "{reply:?}");
    Ok(())
}

#[tokio::test]
async fn drain_abandons_a_dispatch_still_running_at_its_timeout() -> Result<(), Box<dyn Error>> {
    let (rig, serving) = Rig::serving().await?;
    let _reply = rig.dispatch_held().await?;
    rig.cancel.cancel();

    tokio::time::timeout(WAIT, serving.drain(Duration::from_millis(100))).await?;
    rig.release.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert!(
        !rig.finished.load(Ordering::SeqCst),
        "the abandoned dispatch kept running"
    );
    Ok(())
}

#[tokio::test]
async fn a_host_without_a_ledger_has_nothing_to_drain() -> Result<(), Box<dyn Error>> {
    struct NoLedger;
    #[async_trait]
    impl TargetedHost for NoLedger {
        const PROVIDER: ProviderKind = ProviderKind::Vercel;
        type Error = AttemptLedgerError;
        fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
            None
        }
        async fn dispatch(&self, _payload: ProviderDispatchPayload) -> Result<ProviderLease, AttemptLedgerError> {
            Err(AttemptLedgerError::Locked)
        }
        async fn cleanup(&self, request: &ProviderCleanupRequest, _tenant: &TenantId) -> ProviderCleanupResponse {
            ProviderCleanupResponse::Failed {
                identity: request.identity.clone(),
                message: "unused".to_owned(),
            }
        }
    }
    let (_server, client) = nats_common::start_nats().await?;
    let serving = serve_targeted(&client, NoLedger, &CancellationToken::new()).await?;

    tokio::time::timeout(Duration::from_secs(1), serving.drain(WAIT)).await?;
    Ok(())
}
