use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use trogon_sandbox_contract::{LeaseEpoch, ProviderDispatchPayload, RunCommandRequest, TenantId};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::*;
use crate::CelestoSize;

#[tokio::test]
async fn lifecycle_posts_declare_an_empty_body() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let api = CelestoApi::new(format!("{}/v1/computers", server.uri()), "test-credential")?;
    let computer = ComputerId::parse("cmp_celesto")?;
    for action in ["stop", "start"] {
        let endpoint = format!("/v1/computers/cmp_celesto/{action}");
        Mock::given(method("POST"))
            .and(path(endpoint))
            .respond_with(|request: &Request| {
                let empty = request.headers.get("content-length").is_some_and(|value| value == "0");
                ResponseTemplate::new(if empty { 200 } else { 411 })
            })
            .mount(&server)
            .await;
    }
    api.set_running(&computer, false).await?;
    api.set_running(&computer, true).await?;
    Ok(())
}

fn provider(server: &MockServer, path: &Path) -> anyhow::Result<Provider> {
    let api = CelestoApi::new(format!("{}/v1/computers", server.uri()), "test-credential")?;
    Provider::new(
        api,
        CelestoConfig {
            template: "scratch".to_owned(),
            template_version: None,
            size: CelestoSize::Micro,
            state_dir: path.to_owned(),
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

fn scope(dispatch: &ProviderDispatchPayload) -> anyhow::Result<VerbScope> {
    let target = dispatch
        .target
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing test target"))?;
    Ok(VerbScope {
        tenant: dispatch.request.tenant.clone(),
        lease_id: dispatch.lease_id.clone(),
        worker_id: Some(target.worker_id.clone()),
        attempt_id: Some(target.attempt_id.clone()),
        epoch: target.epoch,
    })
}

#[tokio::test]
async fn exact_worker_receipt_fences_operations_and_proves_deletion() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = provider(&server, state.path())?;
    let dispatch = dispatch(&provider)?;
    let scope = scope(&dispatch)?;
    let deleted = Arc::new(AtomicBool::new(false));
    let hidden = Arc::new(AtomicBool::new(false));

    Mock::given(method("POST"))
        .and(path("/v1/computers"))
        .and(header("idempotency-key", "celesto-attempt-celesto"))
        .and(body_json(json!({
            "size_id": "micro",
            "template_id": "scratch",
            "external_volume_enabled": false,
            "network_policy": {"mode":"open"}
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":"cmp_celesto"})))
        .expect(1)
        .mount(&server)
        .await;
    let get_deleted = deleted.clone();
    let get_hidden = hidden.clone();
    Mock::given(method("GET"))
        .and(path("/v1/computers/cmp_celesto"))
        .respond_with(move |_: &Request| {
            if get_hidden.load(Ordering::Relaxed) {
                return ResponseTemplate::new(404);
            }
            if get_deleted.load(Ordering::Relaxed) {
                return ResponseTemplate::new(200).set_body_json(json!({
                    "id": "cmp_celesto", "status": "deleted", "network_policy": null
                }));
            }
            ResponseTemplate::new(200).set_body_json(json!({
                "id": "cmp_celesto",
                "status": "running",
                "size_id":"micro",
                "vcpus": 1,
                "ram_mb":1908,
                "disk_size_mb":19074,
                "template_id": "scratch",
                "external_volume_enabled": false,
                "network_policy": {"mode":"open"}
            }))
        })
        .expect(5)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/computers/cmp_celesto/exec"))
        .and(body_json(
            json!({"command": "cd './relative' && exec 'printf' '%s' 'it'\\''s $HOME'", "timeout": 30}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "stdout": "it's $HOME", "stderr": "", "exit_code": 7, "timed_out": false
        })))
        .expect(1)
        .mount(&server)
        .await;
    let delete_active = deleted.clone();
    Mock::given(method("DELETE"))
        .and(path("/v1/computers/cmp_celesto"))
        .respond_with(move |_: &Request| {
            delete_active.store(true, Ordering::Relaxed);
            ResponseTemplate::new(200).set_body_json(json!({"id":"cmp_celesto", "status":"deleting"}))
        })
        .expect(1)
        .mount(&server)
        .await;

    let receipt = provider.dispatch(dispatch.clone()).await?;
    assert_eq!(receipt, provider.dispatch(dispatch.clone()).await?);
    assert_eq!(receipt.epoch, scope.epoch);
    let command: RunCommandRequest = serde_json::from_value(json!({
        "lease_id": dispatch.lease_id,
        "command": ["printf", "%s", "it's $HOME"],
        "cwd": "relative",
        "timeout_seconds": 30
    }))?;
    let stale = VerbScope {
        epoch: Some(LeaseEpoch::new(6)?),
        ..scope.clone()
    };
    assert!(matches!(
        provider.run(&command, &stale).await,
        Err(ProviderError::Unauthorized)
    ));
    let output = provider.run(&command, &scope).await?;
    assert_eq!(output.exit_code, 7);
    assert_eq!(output.stdout, b"it's $HOME");
    provider.set_running(&command.lease_id, &scope, true, Some(1)).await?;
    provider.set_running(&command.lease_id, &scope, false, Some(1)).await?;
    let cleanup = ProviderCleanupRequest {
        identity: LeaseAttemptIdentity {
            lease_id: dispatch.lease_id,
            provider: PROVIDER,
            target: dispatch.target.ok_or_else(|| anyhow::anyhow!("missing test target"))?,
        },
        intent: CancelIntent::Purge,
    };
    let foreign = TenantId::new("foreign")?;
    assert!(matches!(
        provider.cleanup(&cleanup, Some(&foreign)).await,
        ProviderCleanupResponse::Failed { .. }
    ));
    hidden.store(true, Ordering::Relaxed);
    assert!(matches!(
        provider.cleanup(&cleanup, Some(&scope.tenant)).await,
        ProviderCleanupResponse::Failed { .. }
    ));
    assert_eq!(provider.capacity_used().await?, 1);
    assert!(!deleted.load(Ordering::Relaxed));
    hidden.store(false, Ordering::Relaxed);
    assert!(matches!(
        provider.cleanup(&cleanup, Some(&scope.tenant)).await,
        ProviderCleanupResponse::Cleaned { .. }
    ));
    assert!(matches!(
        provider.run(&command, &scope).await,
        Err(ProviderError::NotHeld)
    ));
    assert_eq!(provider.capacity_used().await?, 0);
    server.verify().await;
    Ok(())
}

#[tokio::test]
async fn ambiguous_create_remains_quarantined_after_restart() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    Mock::given(method("POST"))
        .and(path("/v1/computers"))
        .respond_with(ResponseTemplate::new(504))
        .expect(1)
        .mount(&server)
        .await;
    let first = provider(&server, state.path())?;
    let dispatch = dispatch(&first)?;
    assert!(first.dispatch(dispatch.clone()).await.is_err());
    assert_eq!(first.capacity_used().await?, 1);
    drop(first);

    let restarted = provider(&server, state.path())?;
    assert!(!restarted.drain().await?);
    assert!(restarted.dispatch(dispatch).await.is_err());
    assert_eq!(restarted.capacity_used().await?, 1);
    let requests = server
        .received_requests()
        .await
        .ok_or_else(|| anyhow::anyhow!("missing mock requests"))?;
    assert_eq!(requests.len(), 1);
    server.verify().await;
    Ok(())
}
