#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! A targeted dispatch that asks for an Agent Vault runtime binding is refused, because no egress proxy can
//! substitute the sentinel for a wasmCloud workload.

mod support;

use std::sync::atomic::Ordering;

use serde_json::json;
use support::{RigBuilder, TestResult, ok, payload};
use trogon_sandbox_contract::ProviderDispatchPayload;
use trogon_sandbox_wasmcloud_worker::WasmcloudDispatchError;

fn with_binding(
    mut payload: ProviderDispatchPayload,
    binding: serde_json::Value,
) -> Result<ProviderDispatchPayload, Box<dyn std::error::Error>> {
    let mut wire = serde_json::to_value(&payload.request.spec)?;
    wire["vault_binding"] = binding;
    wire["network_policy"] =
        json!({"user_defined": {"rules": [{"domain":"api.example.com"}], "allow_ranges": [], "deny_ranges": []}});
    payload.request.spec = serde_json::from_value(wire)?;
    Ok(payload)
}

#[tokio::test]
async fn a_vault_binding_dispatch_is_refused_before_anything_is_applied() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    let dispatch = with_binding(
        payload(&rig, "lease-vault", "attempt1")?,
        json!({"session_id": "session-1", "inject_hosts": ["api.example.com"]}),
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
async fn a_dispatch_without_a_vault_binding_is_not_refused_by_the_guard() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    let dispatch = payload(&rig, "lease-plain", "attempt1")?;

    rig.provider.lease_dispatch(&dispatch).await?;

    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 1);
    Ok(())
}
