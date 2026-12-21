#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Full path against a running Cosmonic Desktop: compose, push, apply, invoke, delete.
//!
//! Only workloads in the `trogon-sandbox-p3a` namespace are created, and each one is deleted before
//! the test returns, whether or not the run succeeded. Run with:
//! `cargo test -p trogon-sandbox-wasmcloud-worker --test live_desktop -- --ignored --nocapture`

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use trogon_sandbox_wasmcloud_worker::{
    Composer, DesktopHostControl, GuestAdmission, HostControl, Invoker, MemoryCap, Publisher, RunExit, RunnerArtifacts,
    WorkloadRenderInput, WorkloadState,
};

const NAMESPACE: &str = "trogon-sandbox-p3a";
const REGISTRY: &str = "oci.localhost:8200";
const INGRESS_URL: &str = "http://127.0.0.1:8200";

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

async fn wait_running(control: &DesktopHostControl, name: &str) -> Result<(), String> {
    let started = Instant::now();
    loop {
        let status = control
            .get(NAMESPACE, name)
            .await
            .map_err(|e| e.to_string())?
            .map(|e| e.status);
        if let Some(status) = &status {
            println!("status after {:?}: {:?}", started.elapsed(), status);
            match status.state {
                WorkloadState::Running => return Ok(()),
                WorkloadState::Failed => return Err("the workload failed".to_string()),
                _ => {}
            }
        }
        if started.elapsed() > Duration::from_secs(60) {
            return Err(format!("not running after 60s: {status:?}"));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn full_path(control: &DesktopHostControl, input: &WorkloadRenderInput<'_>) -> Result<(), String> {
    let name = input.name().to_string();
    control.apply(input).await.map_err(|e| format!("apply: {e}"))?;
    println!("applied {}/{name}", input.namespace);
    wait_running(control, &name).await?;
    let host = &input.ingress_host();
    let token = input.run_token.to_string();
    let invoker = Invoker::new().map_err(|e| e.to_string())?;
    let outcome = invoker
        .run(INGRESS_URL, host, &token, Duration::from_secs(30))
        .await
        .map_err(|e| format!("invoke: {e}"))?;
    println!("exit={:?}", outcome.exit);
    println!("stdout={:?}", String::from_utf8_lossy(&outcome.stdout));
    println!("stderr={:?}", String::from_utf8_lossy(&outcome.stderr));
    if outcome.exit != RunExit::Ok {
        return Err("the guest did not exit ok".to_string());
    }
    if String::from_utf8_lossy(&outcome.stdout) != "hello from guest\nGUEST_VAR=live\n" {
        return Err("unexpected stdout".to_string());
    }
    let wrong = invoker.run(INGRESS_URL, host, "wrong", Duration::from_secs(10)).await;
    println!("wrong token: {wrong:?}");
    if !matches!(wrong, Err(trogon_sandbox_wasmcloud_worker::InvokeError::TokenRejected)) {
        return Err("a wrong token was not rejected".to_string());
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Cosmonic Desktop"]
async fn compose_push_apply_invoke_and_delete_on_desktop() {
    let artifacts = RunnerArtifacts::load(&manifest_dir().join("../../../target/components/sandbox-wasmcloud"))
        .await
        .expect("build the components first: mise run sandbox:wasmcloud-runner");
    let guest = std::fs::read(
        manifest_dir().join("../../../target/components/sandbox-wasmcloud/trogon-sandbox-wasmcloud-guest-hello.wasm"),
    )
    .expect("build the components first: mise run sandbox:wasmcloud-runner");
    let admitted = GuestAdmission::admit(guest).expect("admissible");
    let capped = MemoryCap::from_mib(NonZeroU32::new(64).expect("nonzero"))
        .apply(&admitted)
        .expect("caps");
    let composed = Composer::new(artifacts).compose(&capped).expect("composes");

    let published = Publisher::new(REGISTRY)
        .publish("apps/trogon-sandbox-p3a-hello", &composed)
        .await
        .expect("pushes");
    println!("published {}", published.reference());

    let env = BTreeMap::from([("GUEST_VAR".to_string(), "live".to_string())]);
    let input = WorkloadRenderInput {
        namespace: NAMESPACE,
        worker_id: "p3a-live-worker",
        lease_id: "p3a-live",
        attempt: "1",
        image: published.reference(),
        env: &env,
        run_token: "p3a-live-token",
        ingress_domain: "localhost",
        allow_unsigned: true,
        memory_mib: NonZeroU32::new(64).expect("nonzero"),
        allowed_hosts: &[],
    };
    let name = input.name().to_string();

    let control = DesktopHostControl::from_home(&trogon_std::env::SystemEnv).expect("HOME");
    let result = full_path(&control, &input).await;
    let deleted = control.delete(NAMESPACE, &name).await;
    println!("delete: {deleted:?}");
    let after = control.get(NAMESPACE, &name).await;
    println!("get after delete: {after:?}");
    let listed = control.list(NAMESPACE).await;
    println!("list after delete: {listed:?}");

    result.expect("the full path succeeds");
    deleted.expect("deletes");
    // Desktop removes asynchronously, so poll briefly.
    let started = Instant::now();
    while control.get(NAMESPACE, &name).await.expect("get").is_some() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the workload was not removed"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
