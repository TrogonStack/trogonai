#![cfg(target_os = "linux")]

//! A worker writes `Preparing` and dies before the guest starts or binds its bootstrap, so a successor must prove the
//! guest empty, settle the record, and keep a late bootstrap from running the command.

mod launch_scope_support;
mod native_command_support;
mod test_support;

use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use launch_scope_support::{TENANT, configured, plain, verified};
use native_command_support::command_deadline_support::{Reply, Request, TestResult, lease_sandbox, run_request};
use native_command_support::{Guest, NativeEnvd, is_launch, start};
use serde_json::{Value, json};
use trogon_sandbox_contract::{
    CancelCommandLaunchRequest, CancelCommandLaunchResponse, LaunchKey, LeaseError, LeaseId, ProviderKind,
    RunCommandRequest, RunCommandResponse, TenantId,
};
use trogon_sandbox_e2b_worker::{E2bExec, LeaseSandbox};
use trogon_sandbox_protocol::{subjects, tenant_scoped_kv_key};

const LEASE: &str = "abandoned-preparing-lease";
const KEY: &str = "abandoned-preparing-key";
const EFFECT: &str = "abandoned-preparing-effect";

fn request(guest: &Guest) -> TestResult<RunCommandRequest> {
    let effect = guest.path(EFFECT);
    run_request(json!({
        "lease_id": LEASE,
        "launch_key": KEY,
        "require_launch_cancellation": true,
        "command": ["bash", "-c", "printf forbidden >\"$1\"; sleep 60", "effect", effect.to_string_lossy()],
        "detached": true,
        "deadline": "lease",
        "run_as_user": "root",
    }))
}

async fn run_signed(
    exec: &E2bExec,
    sandbox: &LeaseSandbox,
    request: &RunCommandRequest,
) -> TestResult<RunCommandResponse> {
    let subject = subjects::provider_run_command(ProviderKind::E2b, &LeaseId::new(LEASE));
    let (scope, payload) = verified(request, &subject, LEASE)?;
    Ok(exec
        .handle_run_command_with_scope(sandbox, request, &scope, &payload)
        .await)
}

async fn cancel_signed(
    exec: &E2bExec,
    sandbox: &LeaseSandbox,
    request: &CancelCommandLaunchRequest,
) -> TestResult<CancelCommandLaunchResponse> {
    let subject = subjects::provider_cancel_command_launch(ProviderKind::E2b, &LeaseId::new(LEASE));
    let (scope, payload) = verified(request, &subject, LEASE)?;
    Ok(exec
        .handle_cancel_command_launch_with_scope(sandbox, request, &scope, &payload)
        .await)
}

fn failed_with(response: &RunCommandResponse, fragment: &str) -> bool {
    matches!(response, RunCommandResponse::Denied(LeaseError::Backend { message }) if message.contains(fragment))
}

fn canceled_denial(response: &RunCommandResponse) -> bool {
    matches!(response, RunCommandResponse::Denied(LeaseError::InvalidSpec { .. }))
}

async fn custody_record(client: &async_nats::Client) -> TestResult<Value> {
    let context = async_nats::jetstream::new(client.clone());
    let store = context.get_key_value("sandbox-e2b-command-custody").await?;
    let key = tenant_scoped_kv_key(&TenantId::new(TENANT)?, &serde_json::to_string(&(LEASE, KEY))?);
    let bytes = store.get(&key).await?.ok_or("command custody record is absent")?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Holds the first native bootstrap request before it reaches the guest, so the test can end its worker while the
/// record is still `Preparing`.
struct HeldLaunch {
    envd: NativeEnvd,
    captured: Arc<Mutex<Option<Request>>>,
    release: std::sync::mpsc::Sender<()>,
}

impl HeldLaunch {
    async fn start(guest: Arc<Guest>) -> TestResult<Self> {
        let captured = Arc::new(Mutex::new(None));
        let held = Arc::clone(&captured);
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        let envd = plain(
            NativeEnvd::start_with(guest, move |_, request| {
                if !is_launch(request) {
                    return Ok(None);
                }
                *held.lock().unwrap_or_else(PoisonError::into_inner) = Some(request.clone());
                let _ = released
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .recv_timeout(Duration::from_secs(20));
                Ok(Some(Reply::cut_short()))
            })
            .await,
        )?;
        Ok(Self {
            envd,
            captured,
            release,
        })
    }

    async fn wait_captured(&self) -> TestResult<Request> {
        for _ in 0..500 {
            if let Some(request) = self.captured.lock().unwrap_or_else(PoisonError::into_inner).clone() {
                return Ok(request);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err("the launcher never reached the guest".into())
    }

    fn release(&self) {
        let _ = self.release.send(());
    }

    async fn shutdown(self) {
        self.envd.shutdown().await;
    }
}

/// Leaves a real `Preparing` record behind by aborting the worker after its preparing write and before the guest runs
/// the bootstrap.
async fn abandoned_preparing(guest: Arc<Guest>, broker: &test_support::LocalNats) -> TestResult<(Request, HeldLaunch)> {
    let held = HeldLaunch::start(Arc::clone(&guest)).await?;
    let exec = configured(async_nats::jetstream::new(broker.client.clone()))?;
    let sandbox = lease_sandbox(&held.envd.url, LEASE)?;
    let request = request(&guest)?;
    let subject = subjects::provider_run_command(ProviderKind::E2b, &LeaseId::new(LEASE));
    let (scope, payload) = verified(&request, &subject, LEASE)?;
    let task = tokio::spawn(async move {
        exec.handle_run_command_with_scope(&sandbox, &request, &scope, &payload)
            .await
    });
    let captured = held.wait_captured().await?;
    task.abort();
    let _ = task.await;
    held.release();
    let record = custody_record(&broker.client).await?;
    assert_eq!(record["phase"], "preparing");
    assert!(record["execution"].is_null());
    Ok((captured, held))
}

async fn late_bootstrap_is_blocked(guest: &Guest, captured: &Request) -> TestResult {
    plain(start(guest, captured))?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        plain(guest.effect(EFFECT))?.is_none(),
        "the late bootstrap ran the command"
    );
    assert!(
        guest.bindings.lock().unwrap_or_else(PoisonError::into_inner).is_empty(),
        "the late bootstrap established a native process"
    );
    let paths = plain(guest.execution_paths())?;
    assert_eq!(paths.len(), 1, "the proof left {paths:?}");
    assert!(paths[0].is_file(), "the proof must leave its fence marker: {paths:?}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_abandoned_preparing_launch_settles_failed_and_blocks_the_late_bootstrap() -> TestResult {
    let broker = test_support::LocalNats::start().await;
    let guest = plain(Guest::create())?;
    let (captured, held) = abandoned_preparing(Arc::clone(&guest), &broker).await?;
    let observed = async {
        let successor = configured(async_nats::jetstream::new(broker.client.clone()))?;
        let sandbox = lease_sandbox(&held.envd.url, LEASE)?;
        let retried = run_signed(&successor, &sandbox, &request(&guest)?).await?;
        assert!(
            failed_with(&retried, "failed before its command started"),
            "{retried:?}"
        );
        let record = custody_record(&broker.client).await?;
        assert_eq!(record["phase"], "failed");
        assert!(record["execution"].is_null());
        assert_eq!(record["cancel_requested"], false);
        late_bootstrap_is_blocked(&guest, &captured).await?;
        let replayed = run_signed(&successor, &sandbox, &request(&guest)?).await?;
        assert!(
            failed_with(&replayed, "failed before its command started"),
            "{replayed:?}"
        );
        Ok::<_, Box<dyn std::error::Error>>(())
    }
    .await;
    held.shutdown().await;
    plain(guest.cleanup())?;
    observed
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_untrusted_marker_keeps_retry_and_cancellation_pending_until_the_guest_clears() -> TestResult {
    let broker = test_support::LocalNats::start().await;
    let guest = plain(Guest::create())?;
    let (captured, held) = abandoned_preparing(Arc::clone(&guest), &broker).await?;
    let observed = async {
        let record = custody_record(&broker.client).await?;
        let execution_id = record["execution_id"]
            .as_str()
            .ok_or("the record has no execution identity")?;
        let marker = format!("/tmp/.trogon-exec-{execution_id}");
        std::fs::write(&marker, b"")?;
        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o644))?;
        let successor = configured(async_nats::jetstream::new(broker.client.clone()))?;
        let sandbox = lease_sandbox(&held.envd.url, LEASE)?;
        let retried = run_signed(&successor, &sandbox, &request(&guest)?).await?;
        assert!(
            failed_with(&retried, "pending its original native bootstrap"),
            "{retried:?}"
        );
        let cancel = CancelCommandLaunchRequest {
            lease_id: LeaseId::new(LEASE),
            launch_key: LaunchKey::new(KEY)?,
        };
        let response = cancel_signed(&successor, &sandbox, &cancel).await?;
        assert!(
            matches!(response, CancelCommandLaunchResponse::Pending { .. }),
            "{response:?}"
        );
        let pending = custody_record(&broker.client).await?;
        assert_eq!(pending["phase"], "preparing");
        assert_eq!(pending["cancel_requested"], true);
        assert_eq!(std::fs::metadata(&marker)?.permissions().mode() & 0o777, 0o644);

        std::fs::remove_file(&marker)?;
        let response = cancel_signed(&successor, &sandbox, &cancel).await?;
        assert_eq!(response, CancelCommandLaunchResponse::Canceled { execution_id: None });
        assert_eq!(custody_record(&broker.client).await?["phase"], "canceled");
        late_bootstrap_is_blocked(&guest, &captured).await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    }
    .await;
    held.shutdown().await;
    plain(guest.cleanup())?;
    observed
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_abandoned_preparing_launch_settles_canceled_when_cancellation_reached_it_first() -> TestResult {
    let broker = test_support::LocalNats::start().await;
    let guest = plain(Guest::create())?;
    let (captured, held) = abandoned_preparing(Arc::clone(&guest), &broker).await?;
    let observed = async {
        let successor = configured(async_nats::jetstream::new(broker.client.clone()))?;
        let sandbox = lease_sandbox(&held.envd.url, LEASE)?;
        let cancel = CancelCommandLaunchRequest {
            lease_id: LeaseId::new(LEASE),
            launch_key: LaunchKey::new(KEY)?,
        };
        let response = cancel_signed(&successor, &sandbox, &cancel).await?;
        assert_eq!(response, CancelCommandLaunchResponse::Canceled { execution_id: None });
        let record = custody_record(&broker.client).await?;
        assert_eq!(record["phase"], "canceled");
        assert_eq!(record["cancel_requested"], true);
        assert!(record["execution"].is_null());
        let retried = run_signed(&successor, &sandbox, &request(&guest)?).await?;
        assert!(canceled_denial(&retried), "{retried:?}");
        late_bootstrap_is_blocked(&guest, &captured).await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    }
    .await;
    held.shutdown().await;
    plain(guest.cleanup())?;
    observed
}
