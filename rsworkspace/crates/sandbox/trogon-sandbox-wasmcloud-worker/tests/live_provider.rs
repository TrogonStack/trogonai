#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! A lease through the real provider against a running Cosmonic Desktop: the real composer,
//! registry push, host apply, ingress invoke and delete. Only the guest comes from a fixture
//! instead of a registry pull.
//!
//! Only workloads in the `trogon-sandbox-p3b` namespace are created, and each is deleted before the
//! test returns. It needs `target/components`, which `mise run sandbox:wasmcloud-runner` builds. Run
//! with: `cargo test -p trogon-sandbox-wasmcloud-worker --test live_provider -- --ignored --nocapture`

mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use trogon_sandbox_contract::{LeaseId, LifecycleEvent, ProviderKind};
use trogon_sandbox_protocol::{AttemptLedger, Provider};
use trogon_sandbox_wasmcloud_worker::{
    Composer, DesktopHostControl, HostControl, Invoker, Publisher, RegistryImageRetirer, RunnerArtifacts,
    WasmcloudConfig, WasmcloudPorts, WasmcloudProvider,
};

use support::{FakeGuests, Recorder, request};

const NAMESPACE: &str = "trogon-sandbox-p3b";

async fn clear(control: &DesktopHostControl) {
    for entry in control.list(NAMESPACE).await.expect("list") {
        let _ = control.delete(NAMESPACE, &entry.name).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Cosmonic Desktop"]
async fn a_lease_runs_on_desktop_through_the_provider() {
    let components = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/components/sandbox-wasmcloud");
    let artifacts = RunnerArtifacts::load(&components)
        .await
        .expect("build the components first: mise run sandbox:wasmcloud-runner");
    let control = Arc::new(DesktopHostControl::from_home(&trogon_std::env::SystemEnv).expect("HOME"));
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger =
        Arc::new(AttemptLedger::open(dir.path().join("ledger.db"), ProviderKind::Wasmcloud, None).expect("ledger"));
    let events = Arc::new(Recorder::default());
    let ports = WasmcloudPorts {
        guests: Arc::new(FakeGuests::default()),
        composer: Arc::new(Composer::new(artifacts)),
        publisher: Arc::new(Publisher::new("oci.localhost:8200")),
        images: Arc::new(RegistryImageRetirer::new("oci.localhost:8200").expect("retirer")),
        host: control.clone(),
        invoker: Arc::new(Invoker::new().expect("client")),
    };
    let config = WasmcloudConfig::new(
        NAMESPACE,
        "oci.localhost:8200/trogon-sandbox".parse().expect("target"),
        "http://127.0.0.1:8200",
        "localhost",
        true,
        2,
    );
    let provider = WasmcloudProvider::with_emitter(ports, config, ledger, events.clone());
    clear(&control).await;

    let mut lease = request().expect("request");
    lease.spec = serde_json::from_value(serde_json::json!({
        "image": { "kind": "registry", "reference": { "registry": "registry.example", "repository": "acme/hello" } },
        "workspace": { "empty": {} },
        "cpu_seconds": 30,
        "memory_mib": 64,
        "env": { "GUEST_VAR": "live" },
        "boot_mode": "entrypoint_default",
    }))
    .expect("spec");
    let result = provider.lease(&lease, &LeaseId::new("p3b-live")).await;
    let leftover = control.list(NAMESPACE).await.expect("list");
    let events = events.events();
    println!("events: {events:#?}");
    clear(&control).await;

    result.expect("the lease runs");
    assert!(leftover.is_empty(), "the lease left a workload behind: {leftover:?}");
    let stdout: String = events
        .iter()
        .filter_map(|event| match event {
            LifecycleEvent::Output {
                stream: trogon_sandbox_contract::OutputStream::Stdout,
                text,
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(stdout, "hello from guest\nGUEST_VAR=live\n");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LifecycleEvent::Completed { .. }))
    );

    let started = Instant::now();
    while !control.list(NAMESPACE).await.expect("list").is_empty() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the namespace did not empty"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
