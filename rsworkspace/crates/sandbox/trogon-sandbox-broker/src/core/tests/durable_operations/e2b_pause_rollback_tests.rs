//! The provider reports both a transition in progress and a completed snapshot as paused.
//! Let the broker finish its pause before the fixture either completes or rolls back the transition.
use super::*;
use crate::active_lease::NatsKvActiveLeaseStore;
use crate::test_support::LocalNats;
use serde_json::json;
use trogon_sandbox_e2b_worker::{E2bApi, E2bConfig, E2bExec, E2bWorkerProvider, Envd};
use trogon_sandbox_protocol::Provider;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SANDBOX: &str = "pause-observation";
const DETAIL: &str = "/sandboxes/pause-observation";

/// Substitute in-process transport for NATS request/reply; use the real worker to answer the broker.
struct PauseBus(E2bWorkerProvider);

#[async_trait::async_trait]
impl crate::bus::BrokerBus for PauseBus {
    async fn request(&self, subject: &str, payload: Bytes) -> anyhow::Result<Bytes> {
        let req: SandboxFreezeRequest = serde_json::from_slice(&payload)?;
        anyhow::ensure!(subject == subjects::provider_pause(ProviderKind::E2b, &req.lease_id));
        freeze_reply(self.0.set_paused_for_lease(&req.lease_id, true).await)
    }

    async fn publish(&self, _subject: &str, _payload: Bytes) -> anyhow::Result<()> {
        Ok(())
    }
}

async fn listed_status(core: &BrokerCore, tenant: &TenantId, lease: &LeaseId) -> anyhow::Result<LeaseStatus> {
    let list = core
        .handle_list_leases(ListLeasesRequest {
            tenant: tenant.clone(),
            tags: SandboxTags::default(),
            status_filter: None,
            cursor: None,
            limit: None,
        })
        .await;
    anyhow::ensure!(list.denied.is_none() && list.leases.len() == 1);
    let item = &list.leases[0];
    anyhow::ensure!(item.lease_id == *lease && item.provider == ProviderKind::E2b);
    Ok(item.status)
}

enum Settlement {
    Completed,
    RolledBack,
}

async fn observe(settlement: Settlement) -> TestResult {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/sandboxes"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(json!({"sandboxID": SANDBOX, "templateID": "base", "envdAccessToken": "fixture"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sandboxes/pause-observation/pause"))
        .respond_with(ResponseTemplate::new(409))
        .expect(1)
        .mount(&server)
        .await;
    let timeout = Duration::from_secs(5);
    let config = E2bConfig::new(url::Url::parse(&server.uri())?, "e2b.test", "fixture")?;
    let observer = E2bApi::new(config.clone(), timeout)?;
    let worker = E2bWorkerProvider::new(
        E2bApi::new(config, timeout)?,
        "base",
        Arc::new(E2bExec::new(Envd::new(timeout)?)),
    );
    let request = make_request(vec![ProviderKind::E2b])?;
    let tenant = request.tenant.clone();
    let lease = LeaseId::new("pause-lease");
    let grant = worker.lease(&request, &lease).await?;
    let mut record = running_source_record(&tenant, &lease)?;
    record.sandbox_id = grant.sandbox_id.as_str().to_owned();
    record.provider = ProviderKind::E2b;
    record.spec = request.spec;
    let nats = LocalNats::start().await;
    let js = async_nats::jetstream::new(nats.fresh_client().await);
    let active = Arc::new(NatsKvActiveLeaseStore::new(js.clone(), "leases").await?);
    active.put(&record).await?;
    let ledger = Arc::new(NatsKvOperationStore::new(js, "operations", 1).await?);
    let bus = Arc::new(PauseBus(worker));
    let core = core_over(bus.clone(), active.clone(), ledger.clone(), "broker-a")?;
    assert_eq!(listed_status(&core, &tenant, &lease).await?, LeaseStatus::Running);

    let transitioning = server
        .register_as_scoped(
            Mock::given(method("GET"))
                .and(path(DETAIL))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"sandboxID": SANDBOX, "state": "paused"})),
                )
                .expect(1),
        )
        .await;
    let pause = pause_with(&tenant, &lease, "observed-pause", 600)?;
    let acknowledged = core.handle_pause_lease(pause.clone()).await;
    assert!(
        matches!(acknowledged, PauseLeaseResponse::Paused { .. }),
        "{acknowledged:?}"
    );
    assert_eq!(listed_status(&core, &tenant, &lease).await?, LeaseStatus::Paused);
    drop(transitioning);

    let (detail, expected_native) = match settlement {
        Settlement::Completed => (
            json!({"sandboxID": SANDBOX, "state": "paused", "pauseMode": "full"}),
            "paused",
        ),
        Settlement::RolledBack => (json!({"sandboxID": SANDBOX, "state": "running"}), "running"),
    };
    Mock::given(method("GET"))
        .and(path(DETAIL))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail))
        .expect(2)
        .mount(&server)
        .await;
    assert_eq!(observer.get_sandbox(SANDBOX).await?.state, expected_native);

    core.reconcile_stalled_freezes().await;
    assert_eq!(listed_status(&core, &tenant, &lease).await?, LeaseStatus::Paused);
    drop(core);
    let replacement = core_over(bus, active, ledger, "broker-b")?;
    replacement.recover_operations().await;
    replacement.reconcile_stalled_freezes().await;
    assert_eq!(replacement.handle_pause_lease(pause).await, acknowledged);
    assert_eq!(listed_status(&replacement, &tenant, &lease).await?, LeaseStatus::Paused);
    assert_eq!(observer.get_sandbox(SANDBOX).await?.state, expected_native);
    let operation = replacement
        .operations
        .as_ref()
        .context("operation ledger")?
        .get(&tenant, &op_id("observed-pause")?)
        .await?
        .context("pause result missing")?;
    assert_eq!(operation.record.state, OperationState::Succeeded);
    Ok(())
}

#[tokio::test]
async fn completed_native_pause_agrees_with_the_broker_after_recovery() -> TestResult {
    observe(Settlement::Completed).await
}

#[tokio::test]
async fn rolled_back_native_pause_still_lists_as_paused_after_recovery() -> TestResult {
    observe(Settlement::RolledBack).await
}
