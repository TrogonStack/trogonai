#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! A targeted dispatch that asks for an Agent Vault runtime binding is refused, because no egress proxy can
//! substitute the sentinel for a wasmCloud workload.

mod support;

use std::sync::atomic::Ordering;

use serde_json::json;
use support::{RigBuilder, TestResult, ok, payload};
use trogon_sandbox_contract::ProviderDispatchPayload;
use trogon_sandbox_wasmcloud_worker::WasmcloudDispatchError;

fn with_env(
    mut payload: ProviderDispatchPayload,
    env: serde_json::Value,
) -> Result<ProviderDispatchPayload, Box<dyn std::error::Error>> {
    let mut wire = serde_json::to_value(&payload.request.spec)?;
    wire["env"] = env;
    payload.request.spec = serde_json::from_value(wire)?;
    Ok(payload)
}

#[tokio::test]
async fn a_vault_binding_dispatch_is_refused_before_anything_is_applied() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    let dispatch = with_env(
        payload(&rig, "lease-vault", "attempt1")?,
        json!({ "TROGON_VAULT_SESSION_ID": "session-1", "TROGON_VAULT_INJECT_HOSTS": "api.example.com" }),
    )?;

    let refused = rig.provider.lease_dispatch(&dispatch).await;

    assert!(
        matches!(refused, Err(WasmcloudDispatchError::VaultBindingUnsupported(_))),
        "{refused:?}"
    );
    assert_eq!(rig.host.applies.load(Ordering::SeqCst), 0);
    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_dispatch_without_the_vault_keys_is_not_refused_by_the_guard() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    let dispatch = payload(&rig, "lease-plain", "attempt1")?;

    rig.provider.lease_dispatch(&dispatch).await?;

    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 1);
    Ok(())
}
