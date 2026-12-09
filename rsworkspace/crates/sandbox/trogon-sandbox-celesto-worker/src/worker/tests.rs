use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use trogon_sandbox_contract::ProviderDispatchPayload;
use trogon_sandbox_observability::{Health, NotReady, Readiness};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::api::CelestoApi;
use crate::{CelestoConfig, CelestoSize};

fn provider(server: &MockServer, state: &Path) -> anyhow::Result<Provider> {
    Provider::new(
        CelestoApi::new(format!("{}/v1/computers", server.uri()), "test-credential")?,
        CelestoConfig {
            template: "scratch".to_owned(),
            template_version: None,
            size: CelestoSize::Micro,
            state_dir: state.to_owned(),
            max_leases: 1,
            worker_id: None,
        },
    )
}

fn dispatch(provider: &Provider) -> anyhow::Result<ProviderDispatchPayload> {
    Ok(serde_json::from_value(json!({
        "lease_id": "lease-celesto",
        "target": {
            "worker_id": provider.ledger.worker_id(),
            "attempt_id": "attempt-celesto",
            "epoch": 7
        },
        "request": {
            "tenant": "tenant-celesto",
            "provider_pref": ["celesto"],
            "ttl_seconds": 60,
            "idempotency_key": "request-celesto",
            "persistent": false,
            "spec": {
                "image": { "kind": "registry", "reference": { "registry": "", "repository": "scratch" } },
                "workspace": {"empty": {}},
                "env": {},
                "cpu_seconds": 60,
                "memory_mib": 1908
            }
        }
    }))?)
}

async fn ambiguous_provider(server: &MockServer, state: &Path) -> anyhow::Result<Arc<Provider>> {
    Mock::given(method("POST"))
        .and(path("/v1/computers"))
        .respond_with(ResponseTemplate::new(504))
        .mount(server)
        .await;
    let provider = Arc::new(provider(server, state)?);
    let dispatch = dispatch(&provider)?;
    assert!(provider.dispatch(dispatch).await.is_err());
    Ok(provider)
}

#[tokio::test]
async fn readiness_waits_for_successful_recovery_and_subscriptions() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = provider(&server, state.path())?;
    let health = Health::new();
    let subscribed = AtomicBool::new(false);

    initialize(&health, &provider, || async {
        subscribed.store(true, Ordering::SeqCst);
        Ok::<_, anyhow::Error>(())
    })
    .await?;

    assert!(subscribed.load(Ordering::SeqCst));
    assert_eq!(health.readiness(), Readiness::Ready);
    Ok(())
}

#[tokio::test]
async fn failed_recovery_keeps_the_worker_unready_and_unsubscribed() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = ambiguous_provider(&server, state.path()).await?;
    let health = Health::new();
    let subscribed = AtomicBool::new(false);

    let result = initialize(&health, &provider, || async {
        subscribed.store(true, Ordering::SeqCst);
        Ok::<_, anyhow::Error>(())
    })
    .await;

    assert!(result.is_err());
    assert!(!subscribed.load(Ordering::SeqCst));
    assert!(matches!(health.readiness(), Readiness::NotReady(NotReady::Starting)));
    Ok(())
}

#[tokio::test]
async fn a_subscription_or_flush_failure_keeps_the_worker_unready() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = provider(&server, state.path())?;
    let health = Health::new();

    let result = initialize(&health, &provider, || async {
        Err::<(), _>(anyhow::anyhow!("subscription flush failed"))
    })
    .await;

    assert!(result.is_err());
    assert!(matches!(health.readiness(), Readiness::NotReady(NotReady::Starting)));
    Ok(())
}
