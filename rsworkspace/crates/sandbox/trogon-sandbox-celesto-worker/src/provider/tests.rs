use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::json;
use trogon_sandbox_contract::{CancelIntent, LeaseEpoch, ProviderDispatchPayload, RunCommandRequest, TenantId};
use trogon_sandbox_protocol::SizedResource;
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

fn provider_with(server: &MockServer, path: &Path, max_leases: u32, key: &str) -> anyhow::Result<Provider> {
    let api = CelestoApi::new(format!("{}/v1/computers", server.uri()), key)?;
    Provider::new(
        api,
        CelestoConfig {
            template: "scratch".to_owned(),
            template_version: None,
            size: CelestoSize::Micro,
            state_dir: path.to_owned(),
            max_leases,
            worker_id: None,
        },
    )
}

pub(super) fn provider(server: &MockServer, path: &Path) -> anyhow::Result<Provider> {
    provider_with(server, path, 1, "test-credential")
}

fn dispatch_for(provider: &Provider, lease_id: &str, attempt_id: &str) -> anyhow::Result<ProviderDispatchPayload> {
    Ok(serde_json::from_value(json!({
        "lease_id": lease_id,
        "target": {
            "worker_id": provider.ledger.worker_id(),
            "attempt_id": attempt_id,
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

pub(super) fn dispatch(provider: &Provider) -> anyhow::Result<ProviderDispatchPayload> {
    dispatch_for(provider, "lease-celesto", "attempt-celesto")
}

fn cleanup_for(dispatch: &ProviderDispatchPayload, intent: CancelIntent) -> anyhow::Result<ProviderCleanupRequest> {
    let target = dispatch
        .target
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing test target"))?;
    Ok(ProviderCleanupRequest {
        identity: LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: PROVIDER,
            target,
        },
        intent,
    })
}

fn running_computer(id: &str) -> serde_json::Value {
    json!({
        "id": id,
        "status": "running",
        "size_id":"micro",
        "vcpus": 1,
        "ram_mb":1908,
        "disk_size_mb":19074,
        "template_id": "scratch",
        "external_volume_enabled": false,
        "network_policy": {"mode":"open"}
    })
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

#[tokio::test]
async fn ambiguous_create_preserves_operator_evidence() -> anyhow::Result<()> {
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

    let evidence_dir = state.path().join("evidence");
    let files = std::fs::read_dir(&evidence_dir)?.collect::<Result<Vec<_>, _>>()?;
    assert_eq!(files.len(), 1);
    let evidence: serde_json::Value = serde_json::from_slice(&std::fs::read(files[0].path())?)?;
    assert_eq!(evidence["create"]["idempotency_key"], "celesto-attempt-celesto");
    assert_eq!(evidence["create"]["state"], "unconfirmed");
    assert_eq!(evidence["create"]["request"]["template_id"], "scratch");

    let cleanup = cleanup_for(&dispatch, CancelIntent::Purge)?;
    let reply = first.cleanup(&cleanup, Some(&dispatch.request.tenant)).await;
    match reply {
        ProviderCleanupResponse::Failed { message, .. } => {
            assert!(message.contains("celesto-attempt-celesto"), "{message}");
        }
        other => {
            return Err(anyhow::anyhow!(
                "ambiguous create must stay operator-reconcilable: {other:?}"
            ));
        }
    }
    drop(first);

    let restarted = provider(&server, state.path())?;
    assert!(!restarted.drain().await?);
    let requests = server
        .received_requests()
        .await
        .ok_or_else(|| anyhow::anyhow!("missing mock requests"))?;
    assert_eq!(requests.iter().filter(|request| request.method == "POST").count(), 1);
    Ok(())
}

#[tokio::test]
async fn replacement_dispatch_does_not_overwrite_an_active_slot() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let creates = Arc::new(AtomicUsize::new(0));
    let create_count = creates.clone();
    Mock::given(method("POST"))
        .and(path("/v1/computers"))
        .respond_with(move |_: &Request| {
            let id = if create_count.fetch_add(1, Ordering::SeqCst) == 0 {
                "cmp_celesto"
            } else {
                "cmp_replacement"
            };
            ResponseTemplate::new(201).set_body_json(json!({"id": id}))
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(|request: &Request| {
            let id = request.url.path().rsplit('/').next().unwrap_or("cmp_celesto");
            ResponseTemplate::new(200).set_body_json(running_computer(id))
        })
        .mount(&server)
        .await;

    let mut first = provider_with(&server, state.path(), 2, "test-credential")?;
    let dispatch = dispatch(&first)?;
    first.dispatch(dispatch).await?;
    // Simulate a ledger/view divergence: the provider must still refuse to
    // replace the lease's live slot even if a fresh ledger admits an attempt.
    first.ledger = Arc::new(AttemptLedger::open(
        state.path().join("replacement.sqlite"),
        PROVIDER,
        Some(first.ledger.worker_id().clone()),
    )?);
    let replacement = dispatch_for(&first, "lease-celesto", "attempt-replacement")?;
    assert!(first.dispatch(replacement).await.is_err());
    assert_eq!(creates.load(Ordering::SeqCst), 1);
    let slot = first
        .slot(&LeaseId::new("lease-celesto"))
        .await
        .ok_or_else(|| anyhow::anyhow!("missing active slot"))?;
    let active = slot.lock().await;
    assert_eq!(
        active
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("active slot was cleared"))?
            .assignment
            .target
            .attempt_id
            .as_str(),
        "attempt-celesto"
    );
    Ok(())
}

#[tokio::test]
async fn cleanup_does_not_wait_for_foreground_exec() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = Arc::new(provider(&server, state.path())?);
    let dispatch = dispatch(&provider)?;
    let scope = scope(&dispatch)?;
    let cleanup = cleanup_for(&dispatch, CancelIntent::Purge)?;
    let deleted = Arc::new(AtomicBool::new(false));

    Mock::given(method("POST"))
        .and(path("/v1/computers"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":"cmp_celesto"})))
        .expect(1)
        .mount(&server)
        .await;
    let get_deleted = deleted.clone();
    Mock::given(method("GET"))
        .and(path("/v1/computers/cmp_celesto"))
        .respond_with(move |_: &Request| {
            if get_deleted.load(Ordering::Relaxed) {
                return ResponseTemplate::new(200).set_body_json(json!({
                    "id": "cmp_celesto", "status": "deleted", "network_policy": null
                }));
            }
            ResponseTemplate::new(200).set_body_json(running_computer("cmp_celesto"))
        })
        .mount(&server)
        .await;
    let (exec_started_tx, exec_started_rx) = std::sync::mpsc::channel();
    Mock::given(method("POST"))
        .and(path("/v1/computers/cmp_celesto/exec"))
        .respond_with(move |_: &Request| {
            let _ = exec_started_tx.send(());
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(10))
                .set_body_json(json!({
                    "stdout": "done", "stderr": "", "exit_code": 0, "timed_out": false
                }))
        })
        .expect(1)
        .mount(&server)
        .await;
    let (delete_tx, delete_rx) = std::sync::mpsc::channel();
    let delete_deleted = deleted.clone();
    Mock::given(method("DELETE"))
        .and(path("/v1/computers/cmp_celesto"))
        .respond_with(move |_: &Request| {
            delete_deleted.store(true, Ordering::Relaxed);
            let _ = delete_tx.send(());
            ResponseTemplate::new(200).set_body_json(json!({"id":"cmp_celesto", "status":"deleting"}))
        })
        .expect(1)
        .mount(&server)
        .await;

    provider.dispatch(dispatch.clone()).await?;
    let command: RunCommandRequest = serde_json::from_value(json!({
        "lease_id": dispatch.lease_id,
        "command": ["printf", "done"],
        "cwd": "relative",
        "timeout_seconds": 30
    }))?;
    let run_provider = provider.clone();
    let run_scope = scope.clone();
    let run = tokio::spawn(async move { run_provider.run(&command, &run_scope).await });
    tokio::task::spawn_blocking(move || exec_started_rx.recv_timeout(Duration::from_secs(2))).await??;

    let cleanup_provider = provider.clone();
    let cleanup_request = cleanup.clone();
    let cleanup_tenant = scope.tenant.clone();
    let cleanup_task =
        tokio::spawn(async move { cleanup_provider.cleanup(&cleanup_request, Some(&cleanup_tenant)).await });
    let delete_started = tokio::task::spawn_blocking(move || delete_rx.recv_timeout(Duration::from_secs(2))).await?;
    let deleted_before_exec_finished = delete_started.is_ok();
    run.abort();
    let _ = run.await;
    assert!(matches!(cleanup_task.await?, ProviderCleanupResponse::Cleaned { .. }));
    assert!(
        deleted_before_exec_finished,
        "cleanup waited for the in-flight exec before sending DELETE"
    );
    Ok(())
}

#[tokio::test]
async fn accepted_delete_evidence_survives_restart() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let delete_requested = Arc::new(AtomicBool::new(false));
    let hidden = Arc::new(AtomicBool::new(false));
    let after_delete = Arc::new(AtomicUsize::new(0));

    Mock::given(method("POST"))
        .and(path("/v1/computers"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":"cmp_celesto"})))
        .expect(1)
        .mount(&server)
        .await;
    let get_delete_requested = delete_requested.clone();
    let get_hidden = hidden.clone();
    let get_after_delete = after_delete.clone();
    Mock::given(method("GET"))
        .and(path("/v1/computers/cmp_celesto"))
        .respond_with(move |_: &Request| {
            if get_hidden.load(Ordering::Relaxed) {
                return ResponseTemplate::new(404);
            }
            if get_delete_requested.load(Ordering::Relaxed) {
                return if get_after_delete.fetch_add(1, Ordering::SeqCst) == 0 {
                    ResponseTemplate::new(200).set_body_json(json!({
                        "id": "cmp_celesto", "status": "deleting", "network_policy": null
                    }))
                } else {
                    ResponseTemplate::new(503)
                };
            }
            ResponseTemplate::new(200).set_body_json(running_computer("cmp_celesto"))
        })
        .mount(&server)
        .await;
    let delete_delete_requested = delete_requested.clone();
    Mock::given(method("DELETE"))
        .and(path("/v1/computers/cmp_celesto"))
        .respond_with(move |_: &Request| {
            delete_delete_requested.store(true, Ordering::Relaxed);
            ResponseTemplate::new(200).set_body_json(json!({"id":"cmp_celesto", "status":"deleting"}))
        })
        .expect(1)
        .mount(&server)
        .await;

    let first = provider(&server, state.path())?;
    let dispatch = dispatch(&first)?;
    first.dispatch(dispatch.clone()).await?;
    let cleanup = cleanup_for(&dispatch, CancelIntent::Purge)?;
    assert!(matches!(
        first.cleanup(&cleanup, Some(&dispatch.request.tenant)).await,
        ProviderCleanupResponse::Failed { .. }
    ));
    drop(first);

    hidden.store(true, Ordering::Relaxed);
    let wrong_account = provider_with(&server, state.path(), 1, "other-credential")?;
    assert!(matches!(
        wrong_account.cleanup(&cleanup, Some(&dispatch.request.tenant)).await,
        ProviderCleanupResponse::Failed { .. }
    ));
    drop(wrong_account);

    let restarted = provider(&server, state.path())?;
    assert!(matches!(
        restarted.cleanup(&cleanup, Some(&dispatch.request.tenant)).await,
        ProviderCleanupResponse::Cleaned { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn accepted_transition_with_lost_confirmation_is_typed_unconfirmed() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = provider(&server, state.path())?;
    let dispatch = dispatch(&provider)?;
    let scope = scope(&dispatch)?;
    let stop_accepted = Arc::new(AtomicBool::new(false));

    Mock::given(method("POST"))
        .and(path("/v1/computers"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":"cmp_celesto"})))
        .expect(1)
        .mount(&server)
        .await;
    let get_stop_accepted = stop_accepted.clone();
    Mock::given(method("GET"))
        .and(path("/v1/computers/cmp_celesto"))
        .respond_with(move |_: &Request| {
            if get_stop_accepted.load(Ordering::Relaxed) {
                return ResponseTemplate::new(503);
            }
            ResponseTemplate::new(200).set_body_json(running_computer("cmp_celesto"))
        })
        .mount(&server)
        .await;
    let post_stop_accepted = stop_accepted.clone();
    Mock::given(method("POST"))
        .and(path("/v1/computers/cmp_celesto/stop"))
        .respond_with(move |_: &Request| {
            post_stop_accepted.store(true, Ordering::Relaxed);
            ResponseTemplate::new(200)
        })
        .expect(1)
        .mount(&server)
        .await;

    provider.dispatch(dispatch.clone()).await?;
    let error = provider
        .set_running(&dispatch.lease_id, &scope, false, None)
        .await
        .err()
        .ok_or_else(|| anyhow::anyhow!("accepted stop unexpectedly confirmed"))?;
    assert!(error.is_transition_unconfirmed());
    assert!(matches!(error, ProviderError::TransitionUnconfirmed));
    Ok(())
}

#[tokio::test]
async fn accepted_transition_with_a_terminal_state_is_a_definite_failure() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = provider(&server, state.path())?;
    let dispatch = dispatch(&provider)?;
    let scope = scope(&dispatch)?;
    let stop_accepted = Arc::new(AtomicBool::new(false));

    Mock::given(method("POST"))
        .and(path("/v1/computers"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":"cmp_celesto"})))
        .expect(1)
        .mount(&server)
        .await;
    let get_stop_accepted = stop_accepted.clone();
    Mock::given(method("GET"))
        .and(path("/v1/computers/cmp_celesto"))
        .respond_with(move |_: &Request| {
            if get_stop_accepted.load(Ordering::Relaxed) {
                return ResponseTemplate::new(200).set_body_json(json!({
                    "id": "cmp_celesto", "status": "error", "network_policy": null
                }));
            }
            ResponseTemplate::new(200).set_body_json(running_computer("cmp_celesto"))
        })
        .mount(&server)
        .await;
    let post_stop_accepted = stop_accepted.clone();
    Mock::given(method("POST"))
        .and(path("/v1/computers/cmp_celesto/stop"))
        .respond_with(move |_: &Request| {
            post_stop_accepted.store(true, Ordering::Relaxed);
            ResponseTemplate::new(200)
        })
        .expect(1)
        .mount(&server)
        .await;

    provider.dispatch(dispatch.clone()).await?;
    let error = provider
        .set_running(&dispatch.lease_id, &scope, false, None)
        .await
        .err()
        .ok_or_else(|| anyhow::anyhow!("terminal stop unexpectedly confirmed"))?;
    assert!(!error.is_transition_unconfirmed());
    assert!(matches!(error, ProviderError::Lifecycle));
    Ok(())
}

#[tokio::test]
async fn redriven_transition_with_lost_confirmation_is_typed_unconfirmed() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = provider(&server, state.path())?;
    let dispatch = dispatch(&provider)?;
    let scope = scope(&dispatch)?;
    let redrive = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicUsize::new(0));

    Mock::given(method("POST"))
        .and(path("/v1/computers"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":"cmp_celesto"})))
        .expect(1)
        .mount(&server)
        .await;
    let get_redrive = redrive.clone();
    let get_polls = polls.clone();
    Mock::given(method("GET"))
        .and(path("/v1/computers/cmp_celesto"))
        .respond_with(move |_: &Request| {
            if !get_redrive.load(Ordering::Relaxed) {
                return ResponseTemplate::new(200).set_body_json(running_computer("cmp_celesto"));
            }
            if get_polls.fetch_add(1, Ordering::SeqCst) == 0 {
                return ResponseTemplate::new(200).set_body_json(json!({
                    "id": "cmp_celesto", "status": "stopping", "network_policy": null
                }));
            }
            ResponseTemplate::new(503)
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/computers/cmp_celesto/stop"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    provider.dispatch(dispatch.clone()).await?;
    redrive.store(true, Ordering::Relaxed);
    let error = provider
        .set_running(&dispatch.lease_id, &scope, false, None)
        .await
        .err()
        .ok_or_else(|| anyhow::anyhow!("redriven stop unexpectedly confirmed"))?;
    assert!(error.is_transition_unconfirmed());
    assert!(matches!(error, ProviderError::TransitionUnconfirmed));
    server.verify().await;
    Ok(())
}

#[tokio::test]
async fn close_placement_fences_new_and_inflight_allocations() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider_a = Arc::new(provider(&server, state.path())?);
    let dispatch_a = dispatch(&provider_a)?;
    provider_a.close_placement().await;
    provider_a.close_placement().await;
    assert!(matches!(
        provider_a.dispatch(dispatch_a.clone()).await,
        Err(ProviderError::PlacementClosed)
    ));
    assert!(server.received_requests().await.unwrap_or_default().is_empty());

    let state = tempfile::tempdir()?;
    let provider_b = Arc::new(provider(&server, state.path())?);
    let dispatch_b = dispatch(&provider_b)?;
    let (create_started_tx, create_started_rx) = std::sync::mpsc::channel();
    let (release_create_tx, release_create_rx) = std::sync::mpsc::channel();
    let release_create_rx = Arc::new(std::sync::Mutex::new(release_create_rx));
    Mock::given(method("POST"))
        .and(path("/v1/computers"))
        .respond_with(move |_: &Request| {
            let _ = create_started_tx.send(());
            let _ = release_create_rx
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .recv();
            ResponseTemplate::new(201).set_body_json(json!({"id":"cmp_celesto"}))
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/computers/cmp_celesto"))
        .respond_with(ResponseTemplate::new(200).set_body_json(running_computer("cmp_celesto")))
        .expect(0)
        .mount(&server)
        .await;
    let allocating = {
        let provider = provider_b.clone();
        let dispatch = dispatch_b.clone();
        tokio::spawn(async move { provider.dispatch(dispatch).await })
    };
    tokio::task::spawn_blocking(move || create_started_rx.recv_timeout(Duration::from_secs(2))).await??;
    let closing = {
        let provider = provider_b.clone();
        tokio::spawn(async move { provider.close_placement().await })
    };
    let mut fence_engaged = false;
    for _ in 0..1_000 {
        if provider_b.placement_closed() {
            fence_engaged = true;
            break;
        }
        tokio::task::yield_now().await;
    }
    let close_waited_for_allocation = !closing.is_finished();
    let _ = release_create_tx.send(());
    assert!(fence_engaged, "close_placement did not engage its fence");
    assert!(close_waited_for_allocation);
    assert!(matches!(allocating.await?, Err(ProviderError::PlacementClosed)));
    closing.await?;
    let states = provider_b.ledger.try_states().await?;
    let receipt = states
        .first()
        .and_then(|state| state.receipt.as_ref())
        .ok_or_else(|| anyhow::anyhow!("in-flight create did not persist its receipt"))?;
    assert_eq!(receipt.sandbox_id.as_str(), "cmp_celesto");
    Ok(())
}

#[tokio::test]
async fn a_lease_sized_unlike_the_configured_size_is_refused() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = provider(&server, state.path())?;
    let mut dispatch = dispatch(&provider)?;
    dispatch.request.spec = serde_json::from_value(json!({
        "image": { "kind": "registry", "reference": { "registry": "", "repository": "scratch" } },
        "workspace": {"empty": {}},
        "env": {},
        "cpu_seconds": 60,
        "memory_mib": 2048
    }))?;

    let refused = provider.validate(&dispatch);

    assert!(
        matches!(
            &refused,
            Err(ProviderError::ResourceUnsupported(error)) if error.resource() == SizedResource::MemoryMib
        ),
        "{refused:?}"
    );
    Ok(())
}
