#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Runs the provider conformance suite against the real worker loop on a throwaway NATS server, over
//! fake host ports. The worker runs one workload per lease and serves no `run_command` or file
//! verb, so the target declares [`ExecModel::None`] and only the lease lifecycle checks apply.

mod support;

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_conformance::{ExecModel, Target, assert_conforms};
use trogon_sandbox_contract::{
    OciImageRef, ProviderKind, SandboxImage, SandboxSpec, SandboxSpecParts, WorkerDispatchProtocol, WorkspaceSource,
};
use trogon_sandbox_protocol::{AttemptLedger, DispatchSigner};
use trogon_sandbox_wasmcloud_worker::{
    WasmcloudConfig, WasmcloudPorts, WasmcloudProvider, build_heartbeat, run_worker,
};

use support::{FakeComposer, FakeGuests, FakeHost, FakeInvoker, FakePublisher, NAMESPACE, Script, TestResult};

const SHUTDOWN_WAIT: Duration = Duration::from_secs(10);

fn guest_spec() -> Result<SandboxSpec, Box<dyn std::error::Error>> {
    Ok(SandboxSpec::new(SandboxSpecParts {
        image: SandboxImage::Registry {
            reference: OciImageRef::parse_unqualified("registry.example/acme/hello"),
            pull_secret: None,
        },
        workspace: WorkspaceSource::Empty(Default::default()),
        env: Default::default(),
        cpu_seconds: std::num::NonZeroU32::new(5).ok_or("cpu_seconds")?,
        memory_mib: std::num::NonZeroU32::new(64).ok_or("memory_mib")?,
        snapshot_out: None,
        network_policy: None,
        mounts: Vec::new(),
        drives: Vec::new(),
        exposed_ports: Vec::new(),
        boot_mode: Default::default(),
        working_dir: None,
        user: None,
        privileged: Default::default(),
        wasi_capabilities: None,
        fs_policy: None,
        secret_bindings: Default::default(),
        vault_binding: None,
        platform: Default::default(),
        idle_timeout_seconds: None,
        no_ttl: Default::default(),
        idle_policy: None,
        vcpu_millis: None,
        disk_mib: None,
        retention: Default::default(),
    })?)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_wasmcloud_worker_conforms_as_a_lease_runner() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let dir = tempfile::tempdir()?;
    let ledger = Arc::new(AttemptLedger::open(
        dir.path().join("ledger.db"),
        ProviderKind::Wasmcloud,
        None,
    )?);
    let worker_id = ledger.worker_id().clone();
    let ports = WasmcloudPorts {
        guests: Arc::new(FakeGuests::default()),
        composer: Arc::new(FakeComposer),
        publisher: Arc::new(FakePublisher::default()),
        images: Arc::new(support::FakeImages::default()),
        host: Arc::new(FakeHost::default()),
        invoker: Arc::new(FakeInvoker::new(Script::Ok {
            stdout: "hello\n",
            stderr: "",
        })),
    };
    let config = WasmcloudConfig::new(
        NAMESPACE,
        "oci.localhost:8200/trogon-sandbox".parse()?,
        "http://127.0.0.1:8200",
        "localhost",
        true,
        8,
    );
    let provider = Arc::new(WasmcloudProvider::new(ports, config, ledger, server.jetstream().await));
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(run_worker(client.clone(), provider.clone(), 8, cancel.clone()));
    // The worker subscribes before its first request is served; give it the time to do so.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let heartbeat = build_heartbeat(&worker_id, 8, 0, WorkerDispatchProtocol::TargetedV1);
    let mut target = Target::new(client, ProviderKind::Wasmcloud).for_worker(&heartbeat)?;
    // A targeted dispatch is always signed; the worker's own verification is off in this process.
    target.signer = Some(Arc::new(DispatchSigner::new("k1", [7; 32])));
    target.exec = ExecModel::None;
    target.timeout = Duration::from_secs(15);
    target.spec = Some(guest_spec()?);
    target.checkpoint_running_unsupported = true;
    target.redispatch_idempotent = true;
    let outcome = assert_conforms(&target).await;

    cancel.cancel();
    tokio::time::timeout(SHUTDOWN_WAIT, worker).await???;
    outcome?;
    Ok(())
}
