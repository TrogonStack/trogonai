use super::*;
use crate::active_lease::NatsKvActiveLeaseStore;
use crate::idempotency::NatsKvIdempotencyStore;
use crate::test_support::LocalNats;
use std::sync::atomic::AtomicBool;
use tokio::sync::Notify;

// The broker requires targeted dispatch for Fly, even with a simulated worker.
const PROVIDER: ProviderKind = ProviderKind::Fly;

/// Applies each worker request on arrival and holds only the first pause reply.
#[derive(Default)]
struct DelayedPauseReply {
    paused: AtomicBool,
    pause_requests: AtomicU32,
    changes: AtomicU32,
    first_applied: Notify,
    deliver_reply: Notify,
}

#[async_trait::async_trait]
impl crate::bus::BrokerBus for DelayedPauseReply {
    async fn request(&self, subject: &str, payload: Bytes) -> anyhow::Result<Bytes> {
        let request: SandboxFreezeRequest = serde_json::from_slice(&payload)?;
        let pause = subject == subjects::provider_pause(PROVIDER, &request.lease_id);
        anyhow::ensure!(pause || subject == subjects::provider_resume(PROVIDER, &request.lease_id));
        if self.paused.swap(pause, Ordering::SeqCst) != pause {
            self.changes.fetch_add(1, Ordering::SeqCst);
        }
        if pause && self.pause_requests.fetch_add(1, Ordering::SeqCst) == 0 {
            self.first_applied.notify_one();
            self.deliver_reply.notified().await;
        }
        freeze_reply(SandboxFreezeResponse::Done)
    }

    async fn publish(&self, _subject: &str, _payload: Bytes) -> anyhow::Result<()> {
        Ok(())
    }
}

async fn replica(server: &LocalNats, owner: &str) -> anyhow::Result<BrokerCore> {
    let js = async_nats::jetstream::new(server.fresh_client().await);
    let operations = Arc::new(NatsKvOperationStore::new(js.clone(), "operations", 1).await?);
    let mut core = durable_core(LaunchBus::new(false), operations, owner)?;
    core.active_leases = Arc::new(NatsKvActiveLeaseStore::new(js.clone(), "leases").await?);
    core.idempotency = Arc::new(NatsKvIdempotencyStore::new(js, "idempotency").await?);
    use_targeted_worker(&mut core, PROVIDER).await?;
    Ok(core)
}

#[tokio::test]
async fn delayed_pause_reply_preserves_a_resumed_targeted_lease() -> TestResult {
    let server = LocalNats::start().await;
    let mut first = replica(&server, "broker-a").await?;
    let mut second = replica(&server, "broker-b").await?;
    let create = create_with(PROVIDER, "create")?;
    let tenant = create.tenant.clone();
    let LeaseResponse::Granted(grant) = first.handle_lease_request(create).await else {
        return Err("expected a lease from the targeted worker".into());
    };
    let lease = grant.lease_id;
    let created = first.active_leases.get(&lease).await?.context("created lease")?;
    assert!(
        created.dispatch_attempt.is_some(),
        "exercise the targeted lease update guard"
    );
    let worker = Arc::new(DelayedPauseReply::default());
    first.bus = worker.clone();
    second.bus = worker.clone();

    let pause = pause_with(&tenant, &lease, "pause", 600)?;
    let pause_id = op_id("pause")?;
    let resume_id = op_id("resume")?;
    let ledger = second.operations.as_ref().context("operation store")?;
    let recovery = async {
        worker.first_applied.notified().await;
        assert!(worker.paused.load(Ordering::SeqCst));
        let held = ledger.get(&tenant, &pause_id).await?.context("held pause")?.record;
        assert_eq!(held.state, OperationState::Running);
        assert_eq!(held.attempts, 1);

        assert_eq!(
            second.drive_pending_operations().await,
            0,
            "fresh claim survives the periodic sweep"
        );
        assert_eq!(
            second.recover_operations().await,
            1,
            "startup recovers the unfinished pause"
        );
        let settled = ledger.get(&tenant, &pause_id).await?.context("recovered pause")?.record;
        assert_eq!(settled.state, OperationState::Succeeded);
        assert_eq!(settled.attempts, 2);
        assert_eq!(worker.pause_requests.load(Ordering::SeqCst), 2);
        assert_eq!(worker.changes.load(Ordering::SeqCst), 1, "one effective pause");

        let resume = second
            .handle_resume_lease(ResumeLeaseRequest {
                tenant: tenant.clone(),
                lease_id: lease.clone(),
                operation_id: Some(resume_id.clone()),
            })
            .await;
        assert!(matches!(resume, ResumeLeaseResponse::Resumed { .. }), "{resume:?}");
        let resumed = second.active_leases.get(&lease).await?.context("resumed lease")?;
        assert_eq!(resumed.status, LeaseStatus::Running);
        assert!(!worker.paused.load(Ordering::SeqCst));
        worker.deliver_reply.notify_one();
        Ok::<_, anyhow::Error>((resumed, settled))
    };

    let first_request = async { Ok(first.handle_pause_lease(pause).await) };
    let (reply, (resumed, settled)) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::try_join!(first_request, recovery)
    })
    .await??;
    assert!(matches!(reply, PauseLeaseResponse::Paused { .. }), "{reply:?}");
    assert_eq!(first.active_leases.get(&lease).await?, Some(resumed));
    assert_eq!(
        ledger.get(&tenant, &pause_id).await?.context("final pause")?.record,
        settled
    );
    assert_eq!(
        ledger
            .get(&tenant, &resume_id)
            .await?
            .context("final resume")?
            .record
            .state,
        OperationState::Succeeded
    );
    assert_eq!(worker.changes.load(Ordering::SeqCst), 2, "one pause and one resume");
    Ok(())
}
