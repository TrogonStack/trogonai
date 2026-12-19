#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/wasm_conformance/mod.rs"]
pub(crate) mod wasm_conformance;
#[path = "support/wasm_fixture/mod.rs"]
mod wasm_fixture;
use trogon_sandbox_protocol::terminal_receipt::{TerminalQuery, TerminalReason, TerminalReceipt, TerminalTrust};
use trogon_std::env::{ReadEnv as _, SystemEnv};
#[path = "support/public_stack.rs"]
mod public_stack;

use anyhow::{Context, Result, ensure};
use async_nats::{Client, HeaderMap};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs::File,
    io::Write,
    num::NonZeroU16,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_actor_agent::{
    ActorIdentitySource, AgentState, control_disk_tls, control_router, serve_control_tls,
};
use trogon_sandbox_contract::{DispatchAttemptId, LeaseEpoch, LeaseId, ProviderKind, TenantId, WorkerId};
use trogon_sandbox_protocol::{AUTH_HEADER, DispatchSigner, OP_LEASE_DISPATCH, VerbScope, nats_transfer, subjects};

#[tokio::main]
async fn main() -> Result<()> {
    // With `harness = false` libtest does not answer `--list`, so test runners such as nextest would run the
    // whole scenario while listing and read its log lines as test names. Answer it the way libtest does.
    if std::env::args_os().any(|arg| arg == "--list") {
        if !std::env::args_os().any(|arg| arg == "--ignored") {
            writeln!(std::io::stdout().lock(), "signed_worker: test")?;
        }
        return Ok(());
    }
    if std::env::args_os().nth(1).as_deref() == Some(OsStr::new("--auth-fixture-preflight-only")) {
        let scratch = tempfile::tempdir()?;
        public_stack::auth_preflight_only(scratch.path()).await?;
        writeln!(std::io::stdout().lock(), "AUTH_FIXTURE_PREFLIGHT_ONLY_COMPLETED")?;
        return Ok(());
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--nats-role-preflight-only")) {
        let scratch = tempfile::tempdir()?;
        public_stack::nats_role_fixture::preflight_only(scratch.path()).await?;
        writeln!(std::io::stdout().lock(), "NATS_ROLE_PREFLIGHT_ONLY_COMPLETED")?;
        return Ok(());
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--validate-nats-role-source")) {
        let scratch = tempfile::tempdir()?;
        validate_test_max_leases(scratch.path())?;
        let report = public_stack::nats_role_fixture::validate_source(scratch.path())?;
        writeln!(std::io::stdout().lock(), "{report}")?;
        return Ok(());
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--doctor")) {
        let report = json!({"backend":"apple_virtualization","guest_arch":"arm64","available":true,
            "live_mount":false,"cold_disk_snapshot":false,"metal":false,"memory_restore":false});
        writeln!(std::io::stdout().lock(), "{report}")?;
        return Ok(());
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--kernel")) {
        return guest_peer().await;
    }
    signed_worker().await
}

/// The transport test runs the real guest agent behind the host startup protocol.
async fn guest_peer() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut disk = None;
    let mut state = None;
    while let Some(key) = args.next() {
        let value = args.next().context("missing host argument")?;
        if key == "--control-disk" {
            disk = Some(value);
        } else if key == "--state-dir" {
            state = Some(value);
        }
    }
    let state = PathBuf::from(state.context("missing state directory")?);
    let tls = control_disk_tls(File::open(disk.context("missing control disk")?)?)?;
    let identity = state.join("actor.id");
    if let Some(path) = SystemEnv.var_os("TROGON_SANDBOX_TEST_BOOT_GATE") {
        let gate = PathBuf::from(path);
        if gate.is_file() {
            std::fs::write(gate.with_extension("started"), b"starting")?;
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }
    std::fs::write(&identity, b"transport-test")?;
    let guest = Arc::new(AgentState::new(ActorIdentitySource::new(identity)));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let stop = CancellationToken::new();
    let shutdown = stop.clone();
    tokio::spawn(async move {
        let _ = tokio::io::stdin().read_u8().await;
        shutdown.cancel();
    });
    writeln!(
        std::io::stdout().lock(),
        "{}",
        json!({"state":"running","control_port":port})
    )?;
    serve_control_tls(listener, control_router(guest), tls, stop).await?;
    Ok(())
}

fn artifact(path: &Path) -> Result<Value> {
    Ok(json!({"path":path,"digest":trogon_sandbox_darwin_runtime::digest_boot_file(path)?}))
}

fn fixture_manifest(dir: &Path) -> Result<PathBuf> {
    let asset = dir.join("test-asset");
    std::fs::write(&asset, b"transport fixture")?;
    let asset = artifact(&asset)?;
    let manifest = dir.join("manifest.json");
    std::fs::write(
        &manifest,
        serde_json::to_vec(&json!({
            "image":{"registry":"fixture.invalid","repository":"darwin/guest","digest":asset["digest"]},
            "host":artifact(&std::env::current_exe()?)?, "kernel":asset, "disk":asset, "initrd":asset,
            "max_cpus":1, "max_memory_mib":512, "startup_seconds":20, "boot_args":"",
            "structured_file_ops":true
        }))?,
    )?;
    Ok(manifest)
}

async fn ask(
    client: &Client,
    subject: &str,
    bytes: Vec<u8>,
    headers: Option<HeaderMap>,
    timeout: Duration,
) -> Result<Value> {
    let body = nats_transfer::request(client, subject, bytes.into(), headers, timeout)
        .await
        .with_context(|| format!("request to {subject}"))?;
    Ok(serde_json::from_slice(&body)?)
}

async fn verb(
    client: &Client,
    signer: &DispatchSigner,
    subject: &str,
    body: &Value,
    scope: &VerbScope,
) -> Result<Value> {
    let payload = serde_json::to_vec(body)?;
    let mut headers = HeaderMap::new();
    headers.insert(AUTH_HEADER, signer.sign_verb(subject, &payload, scope)?);
    ask(client, subject, payload, Some(headers), Duration::from_secs(30)).await
}

async fn cancel_during_boot(
    client: &Client,
    signer: &DispatchSigner,
    template: &Value,
    owner: &VerbScope,
    worker: &WorkerId,
    gate: &Path,
) -> Result<()> {
    let scope = VerbScope {
        lease_id: LeaseId::new("cancel-before-grant"),
        attempt_id: Some(DispatchAttemptId::new("cancel-during-boot")?),
        ..owner.clone()
    };
    let provider = ProviderKind::DarwinVm;
    let mut body = template.clone();
    body["lease_id"] = json!(scope.lease_id);
    body["target"]["attempt_id"] = json!(scope.attempt_id);
    body["request"]["idempotency_key"] = json!("slow-boot-request");
    let signed = signer.sign_payload(&serde_json::to_vec(&body)?, OP_LEASE_DISPATCH)?;
    let dispatch = subjects::worker_dispatch(provider, worker);
    let identity = json!({"lease_id":scope.lease_id, "provider":provider, "target":body["target"]});
    std::fs::write(gate, b"delay")?;
    let allocation = ask(client, &dispatch, signed, None, Duration::from_secs(30));
    let cancel = async {
        tokio::time::timeout(Duration::from_secs(15), async {
            while !gate.with_extension("started").is_file() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .context("fixture never entered slow boot")?;
        let request = json!({"identity":identity, "intent":"purge"});
        let result = verb(
            client,
            signer,
            &subjects::worker_cleanup(provider, worker),
            &request,
            &scope,
        )
        .await?;
        ensure!(
            result["outcome"] == "cleaned",
            "in-flight cleanup did not confirm release: {result}"
        );
        Ok::<_, anyhow::Error>(())
    };
    let (allocation, ()) = tokio::try_join!(allocation, cancel)?;
    std::fs::remove_file(gate)?;
    ensure!(
        allocation.get("provider_error").is_some(),
        "cancelled guest produced a grant: {allocation}"
    );
    Ok(())
}

async fn check_command_scope(client: &Client, signer: &DispatchSigner, exec: &str, scope: &VerbScope) -> Result<()> {
    let command = json!({"lease_id":scope.lease_id,"command":["/bin/sh","-c","printf artifact; printf diagnostic >&2; exit 7"],"timeout_seconds":10});
    for wrong in [
        VerbScope {
            tenant: TenantId::new("other")?,
            ..scope.clone()
        },
        VerbScope {
            attempt_id: Some(DispatchAttemptId::new("other")?),
            ..scope.clone()
        },
    ] {
        let response = verb(client, signer, exec, &command, &wrong).await;
        ensure!(
            response.map_or(true, |value| value["outcome"] == "denied"
                || value["error"] == "dispatch_auth"),
            "foreign assignment ran command"
        );
    }
    let output = verb(client, signer, exec, &command, scope).await?;
    ensure!(
        output["exit_code"] == 7 && output["stdout"] == json!(b"artifact") && output["stderr"] == json!(b"diagnostic"),
        "guest command returned unexpected output: {output}"
    );
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum TestFixtureError {
    #[error("test capacity must be UTF-8")]
    CapacityEncoding,
    #[error("test capacity must be a nonzero u16")]
    CapacityParse(#[source] std::num::ParseIntError),
    #[error("test capacity exceeds three leases")]
    CapacityLimit,
    #[error("test capacity requires a real manifest file")]
    Manifest,
    #[error("test capacity requires a real SDK probe file")]
    Probe,
    #[error("lifecycle fixture requires a real SDK probe file")]
    LifecycleProbe,
    #[error("test capacity requires a custody directory")]
    Custody,
    #[error("fixture requires a pinned worker binary directory")]
    PinnedWorker,
}

fn worker_program(
    directory: Option<&OsStr>,
    first_party: bool,
    host_mounts: bool,
) -> std::result::Result<PathBuf, TestFixtureError> {
    match directory {
        Some(directory) if directory.is_empty() => Err(TestFixtureError::PinnedWorker),
        Some(directory) => Ok(PathBuf::from(directory).join("trogon-sandbox-darwin-worker")),
        None if first_party || host_mounts => Err(TestFixtureError::PinnedWorker),
        None => Ok(PathBuf::from(env!("CARGO_BIN_EXE_trogon-sandbox-darwin-worker"))),
    }
}

fn parse_test_max_leases(value: Option<&OsStr>) -> std::result::Result<Option<NonZeroU16>, TestFixtureError> {
    let Some(value) = value else { return Ok(None) };
    let value = value.to_str().ok_or(TestFixtureError::CapacityEncoding)?;
    let capacity: NonZeroU16 = value.parse().map_err(TestFixtureError::CapacityParse)?;
    if capacity.get() > 3 {
        return Err(TestFixtureError::CapacityLimit);
    }
    Ok(Some(capacity))
}

fn test_max_leases(
    value: Option<&OsStr>,
    manifest: Option<&OsStr>,
    probe: Option<&OsStr>,
    custody: Option<&OsStr>,
    lifecycle: bool,
) -> std::result::Result<Option<NonZeroU16>, TestFixtureError> {
    let capacity = parse_test_max_leases(value)?;
    if lifecycle && !probe.is_some_and(|path| Path::new(path).is_file()) {
        return Err(TestFixtureError::LifecycleProbe);
    }
    if capacity.is_some() {
        if !manifest.is_some_and(|path| Path::new(path).is_file()) {
            return Err(TestFixtureError::Manifest);
        }
        if !probe.is_some_and(|path| Path::new(path).is_file()) {
            return Err(TestFixtureError::Probe);
        }
        if !custody.is_some_and(|path| Path::new(path).is_dir()) {
            return Err(TestFixtureError::Custody);
        }
    }
    Ok(capacity)
}

fn apply_test_max_leases(command: &mut tokio::process::Command, capacity: Option<NonZeroU16>) {
    if let Some(capacity) = capacity {
        command.arg("--max-leases").arg(capacity.to_string());
    }
}

const PUBLIC_PRELUDE_CPU_SECONDS: u32 = 60;
const SNAPSHOT_PRELUDE_CPU_SECONDS: u32 = 120;
const _: () = {
    assert!(PUBLIC_PRELUDE_CPU_SECONDS == 60);
    assert!(SNAPSHOT_PRELUDE_CPU_SECONDS == 120);
};

fn managed_prelude_cpu_seconds(sdk_probe: Option<&OsStr>) -> u32 {
    match sdk_probe.map(Path::new).and_then(Path::file_name) {
        Some(name) if name == "darwin-cold.mjs" => SNAPSHOT_PRELUDE_CPU_SECONDS,
        _ => PUBLIC_PRELUDE_CPU_SECONDS,
    }
}

fn validate_test_max_leases(dir: &Path) -> Result<()> {
    ensure!(parse_test_max_leases(None)?.is_none(), "default test capacity changed");
    for value in ["1", "2", "3"] {
        ensure!(
            parse_test_max_leases(Some(OsStr::new(value)))?.is_some(),
            "valid test capacity rejected"
        );
    }
    for value in ["0", "4", "65535", "65536", "", "-1", "not-a-number"] {
        ensure!(
            parse_test_max_leases(Some(OsStr::new(value))).is_err(),
            "invalid test capacity accepted"
        );
    }
    let Err(invalid) = parse_test_max_leases(Some(OsStr::new("65536"))) else {
        anyhow::bail!("invalid test capacity accepted");
    };
    ensure!(
        std::error::Error::source(&invalid).is_some_and(|source| source.is::<std::num::ParseIntError>()),
        "test capacity lost typed parse error"
    );
    ensure!(
        parse_test_max_leases(Some(OsStr::from_bytes(&[0xff]))).is_err(),
        "non-UTF8 test capacity accepted"
    );
    ensure!(
        test_max_leases(None, None, None, None, false)?.is_none(),
        "default capacity requires fixtures"
    );
    let file = dir.join("capacity-fixture");
    std::fs::write(&file, b"fixture")?;
    let value = Some(OsStr::new("3"));
    let file = Some(file.as_os_str());
    let custody = Some(dir.as_os_str());
    for inputs in [
        (None, file, custody),
        (file, None, custody),
        (file, file, None),
        (custody, file, custody),
        (file, custody, custody),
        (file, file, file),
    ] {
        ensure!(
            test_max_leases(value, inputs.0, inputs.1, inputs.2, false).is_err(),
            "incomplete capacity fixtures accepted"
        );
    }
    let capacity = test_max_leases(value, file, file, custody, false)?;
    let mut command = tokio::process::Command::new("unused");
    apply_test_max_leases(&mut command, None);
    ensure!(
        command.as_std().get_args().next().is_none(),
        "default capacity adds CLI override"
    );
    apply_test_max_leases(&mut command, capacity);
    ensure!(
        command
            .as_std()
            .get_args()
            .eq([OsStr::new("--max-leases"), OsStr::new("3")]),
        "capacity CLI override differs"
    );
    Ok(())
}

async fn signed_worker() -> Result<()> {
    let max_leases = test_max_leases(
        SystemEnv.var_os("TROGON_SANDBOX_TEST_MAX_LEASES").as_deref(),
        SystemEnv.var_os("TROGON_SANDBOX_TEST_DARWIN_MANIFEST").as_deref(),
        SystemEnv.var_os("TROGON_SANDBOX_TEST_SDK_PROBE").as_deref(),
        SystemEnv.var_os("TROGON_SANDBOX_TEST_CUSTODY_ROOT").as_deref(),
        SystemEnv.var_os("TROGON_SANDBOX_TEST_WORKER_LIFECYCLE").as_deref() == Some(OsStr::new("1")),
    )?;
    let scratch = tempfile::tempdir()?;
    let dir = scratch.path();
    let first_party = SystemEnv.var_os("SANDBOX_FIRST_PARTY_COLD").as_deref() == Some(std::ffi::OsStr::new("1"));
    let worker_program = worker_program(
        SystemEnv.var_os("TROGON_SANDBOX_TEST_BIN_DIR").as_deref(),
        first_party,
        SystemEnv.var_os("TROGON_SANDBOX_TEST_HOST_MOUNTS").as_deref() == Some(OsStr::new("1")),
    )?;
    let manifest = match SystemEnv.var_os("TROGON_SANDBOX_TEST_DARWIN_MANIFEST") {
        Some(path) => PathBuf::from(path),
        None if first_party => anyhow::bail!("first-party conformance requires TROGON_SANDBOX_TEST_DARWIN_MANIFEST"),
        None => fixture_manifest(dir)?,
    };
    let manifest_json: Value = serde_json::from_reader(File::open(&manifest)?)?;
    wasm_fixture::verify_module(
        &manifest_json,
        first_party,
        SystemEnv.var_os("SANDBOX_ARM64_CORE").as_deref(),
    )?;
    let conformance_enabled = first_party || SystemEnv.var_os("TROGON_SANDBOX_TEST_DARWIN_CONFORMANCE").is_some();
    let conformance_utils = if conformance_enabled {
        wasm_conformance::load(
            wasm_fixture::mode(&manifest_json),
            SystemEnv.var_os(wasm_conformance::UTILS_ENV).as_deref(),
        )?
    } else {
        None
    };
    let managed_slots = SystemEnv
        .var_os("TROGON_SANDBOX_TEST_MANAGED_WORKSPACE_SLOTS_CONFIG")
        .map(PathBuf::from);
    ensure!(
        managed_slots.is_none() || SystemEnv.var_os("TROGON_SANDBOX_TEST_DARWIN_MANIFEST").is_some(),
        "a managed workspace fixture requires a pinned Darwin manifest"
    );
    let timeout = Duration::from_secs(
        manifest_json["startup_seconds"]
            .as_u64()
            .context("missing startup timeout")?
            + 10,
    );
    let server = public_stack::nats_role_fixture::start(dir).await?;
    public_stack::capture_fixture_custody(&server).await?;
    public_stack::qualify_fixture(&server).await?;
    let client = server.client().await;
    let mut seed = [0; 32];
    getrandom::fill(&mut seed)?;
    let signer = DispatchSigner::new("worker-test", seed);
    let provider = ProviderKind::DarwinVm;
    let worker = WorkerId::new("transport-worker")?;
    let key_config = tempfile::NamedTempFile::new_in(dir)?;
    let trust_config = tempfile::NamedTempFile::new_in(dir)?;
    let (seed_fixture, public_key) = DispatchSigner::generate_keypair_b64();
    serde_json::to_writer(
        key_config.as_file(),
        &json!({"deployment":"worker-test","seed":seed_fixture}),
    )?;
    serde_json::to_writer(
        trust_config.as_file(),
        &json!({"deployment":"worker-test","workers":{worker.as_str():[public_key]}}),
    )?;
    let lease = LeaseId::new("transport-lease");
    let scope = VerbScope {
        tenant: TenantId::new("transport")?,
        lease_id: lease.clone(),
        worker_id: Some(worker.clone()),
        attempt_id: Some(DispatchAttemptId::new("transport-attempt")?),
        epoch: Some(LeaseEpoch::FIRST),
    };
    let heartbeat = subjects::worker_heartbeat(provider, &worker);
    let mut heartbeats = client.subscribe(heartbeat).await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;
    let mut worker_command = tokio::process::Command::new(&worker_program);
    public_stack::nats_role_fixture::worker_connection(&mut worker_command, server.address())?;
    worker_command
        .kill_on_drop(true)
        .arg("--manifest")
        .arg(&manifest)
        .arg("--state-dir")
        .arg(dir)
        .arg("--worker-id")
        .arg(worker.as_str())
        .arg("--terminal-signer-file")
        .arg(key_config.path())
        .env_remove("TROGON_SANDBOX_WASM_BOOT_DIAGNOSTICS")
        .env("SANDBOX_WORKER_AUTHORITY", "off")
        .env("TROGON_SANDBOX_TEST_BOOT_GATE", dir.join("boot-delay"))
        .env("SANDBOX_DISPATCH_VERIFY", "require")
        .env("SANDBOX_FENCE_EPOCH", "require")
        .env("SANDBOX_DISPATCH_FENCE_FILE", dir.join("fence"))
        .env(
            "SANDBOX_DISPATCH_PUBLIC_KEYS",
            format!("{}:{}", signer.key_id(), signer.public_key_b64()),
        )
        .stdin(Stdio::null());
    apply_test_max_leases(&mut worker_command, max_leases);
    if let Some(config) = &managed_slots {
        worker_command
            .arg("--workspace-slots-config")
            .arg(config)
            .arg("--workspace-slots-tenant")
            .arg(scope.tenant.as_str());
    }
    let mut process = worker_command.spawn()?;
    let advertised = tokio::time::timeout(timeout, heartbeats.next())
        .await?
        .context("heartbeat subscription ended")?;
    let advertised: Value = serde_json::from_slice(&advertised.payload)?;
    let guest = &advertised["profile"]["placement"]["guest"];
    ensure!(
        guest["os"] == "darwin" && guest["architecture"] == "arm64",
        "missing guest advertisement"
    );
    let mut contender_command = tokio::process::Command::new(&worker_program);
    public_stack::nats_role_fixture::worker_connection(&mut contender_command, server.address())?;
    let contender = contender_command
        .arg("--manifest")
        .arg(&manifest)
        .arg("--state-dir")
        .arg(dir)
        .output()
        .await?;
    ensure!(
        !contender.status.success() && String::from_utf8_lossy(&contender.stderr).contains("another worker owns"),
        "second worker acquired live state"
    );
    let target = json!({"worker_id":worker,"attempt_id":scope.attempt_id,"epoch":scope.epoch});
    let identity = json!({"lease_id":lease,"provider":provider,"target":target});
    let cpu_seconds = managed_prelude_cpu_seconds(SystemEnv.var_os("TROGON_SANDBOX_TEST_SDK_PROBE").as_deref());
    let payload = json!({"lease_id": lease, "target":target, "request":{
        "tenant":scope.tenant,"provider_pref":[provider],"spec":{
            "image":{"kind":"registry","reference":manifest_json["image"]},"workspace":{"empty":{}},
            "env":{},"platform":{"guest":guest},"cpu_seconds":cpu_seconds,"memory_mib":512,"network_policy":"deny_all",
            "working_dir":"/tmp"
        }, "ttl_seconds":900,"idempotency_key":"transport-test"
    }});
    let subject = subjects::worker_dispatch(provider, &worker);
    let unsigned = ask(
        &client,
        &subject,
        serde_json::to_vec(&payload)?,
        None,
        Duration::from_secs(5),
    )
    .await?;
    ensure!(
        unsigned.get("decode_error").is_some(),
        "worker accepted unsigned dispatch"
    );
    let mut receipts = Vec::new();
    for _ in 0..2 {
        let signed = signer.sign_payload(&serde_json::to_vec(&payload)?, OP_LEASE_DISPATCH)?;
        receipts.push(ask(&client, &subject, signed, None, timeout).await?);
    }
    ensure!(
        receipts[0].get("sandbox_id").is_some() && receipts[0] == receipts[1],
        "dispatch or retry failed: {:?}",
        receipts
    );
    let foreign_scope = VerbScope {
        tenant: TenantId::new("foreign-cleanup")?,
        ..scope.clone()
    };
    let foreign_cleanup = verb(
        &client,
        &signer,
        &subjects::worker_cleanup(provider, &worker),
        &json!({"identity":identity,"intent":"purge"}),
        &foreign_scope,
    )
    .await?;
    if foreign_cleanup["error"] != "dispatch_auth" {
        let foreign_request = serde_json::from_value(json!({"identity":identity,"intent":"purge"}))?;
        ensure!(
            serde_json::from_value::<trogon_sandbox_contract::ProviderCleanupResponse>(foreign_cleanup)?
                == trogon_sandbox_protocol::refused_cleanup(&foreign_request),
            "foreign tenant cleanup was accepted"
        );
    }
    let exec = subjects::provider_run_command(provider, &lease);
    check_command_scope(&client, &signer, &exec, &scope)
        .await
        .context("legacy signed command checks")?;
    let cleanup = subjects::worker_cleanup(provider, &worker);
    let request = json!({"identity":identity,"intent":"purge"});
    for _ in 0..2 {
        let response = verb(&client, &signer, &cleanup, &request, &scope)
            .await
            .context("legacy signed lease cleanup")?;
        ensure!(
            response["outcome"] == "cleaned" && response["identity"] == identity,
            "cleanup not confirmed: {response}"
        );
    }
    if SystemEnv.var_os("TROGON_SANDBOX_TEST_DARWIN_MANIFEST").is_none() {
        cancel_during_boot(&client, &signer, &payload, &scope, &worker, &dir.join("boot-delay")).await?;
    }
    let state = dir.join("darwin-guests");
    ensure!(
        std::fs::read_dir(&state)?
            .collect::<std::io::Result<Vec<_>>>()?
            .iter()
            .all(|entry| entry.file_name() == "worker.lock" || entry.file_name() == "cold-snapshots")
            && std::fs::read_dir(state.join("cold-snapshots"))?.next().is_none(),
        "guest state survived cleanup"
    );
    if conformance_enabled {
        let mut target = trogon_sandbox_conformance::Target::new(client.clone(), provider)
            .for_worker(&serde_json::from_value(advertised.clone())?)?;
        target.timeout = timeout;
        target.lease_ttl_seconds = u32::try_from(timeout.as_secs())?.saturating_add(120);
        target.spec = Some(serde_json::from_value(payload["request"]["spec"].clone())?);
        target.signer = Some(std::sync::Arc::new(DispatchSigner::new("worker-test", seed)));
        target.redispatch_idempotent = true;
        target.file_root = "/tmp".to_owned();
        target.file_ops = manifest_json["structured_file_ops"].as_bool().unwrap_or(false);
        target.checkpoint_running_unsupported = !manifest_json["cold_disk_snapshots"].is_object();
        if let Some(utils) = conformance_utils {
            target = target.with_uploaded_utils(wasm_conformance::GUEST_UTILS_PATH, utils);
        }
        let failures = trogon_sandbox_conformance::run_suite(&target).await;
        for failure in &failures {
            report_conformance_failure(failure);
        }
        ensure!(
            failures.is_empty(),
            "Darwin provider failed {} conformance checks",
            failures.len()
        );
    }
    let probe = SystemEnv.var_os("TROGON_SANDBOX_TEST_SDK_PROBE").map(PathBuf::from);
    if probe.is_some() || managed_slots.is_some() {
        public_stack::run(
            &server,
            &client,
            &scope.tenant,
            &manifest_json,
            &seed,
            public_stack::WorkerFixture {
                worker: &worker,
                terminal_trust_file: trust_config.path(),
                lifecycle: if SystemEnv.var_os("TROGON_SANDBOX_TEST_WORKER_LIFECYCLE").as_deref()
                    == Some(std::ffi::OsStr::new("1"))
                {
                    Some(public_stack::Lifecycle {
                        process: &mut process,
                        command: &mut worker_command,
                        state_root: dir,
                    })
                } else {
                    None
                },
                probe: probe.as_deref(),
                managed_slots: managed_slots.as_deref(),
            },
        )
        .await?;
        ensure!(
            std::fs::read_dir(&state)?
                .collect::<std::io::Result<Vec<_>>>()?
                .iter()
                .all(|entry| entry.file_name() == "worker.lock" || entry.file_name() == "cold-snapshots"),
            "public lease removal left guest state behind"
        );
    }
    process.kill().await?;
    restart_cleanup_scope(
        &client,
        &signer,
        RestartFixture {
            program: &worker_program,
            manifest: &manifest,
            state: dir,
            nats_address: server.address(),
            terminal_signer: key_config.path(),
            terminal_trust: trust_config.path(),
            max_leases,
        },
        &identity,
        &scope,
        &foreign_scope,
    )
    .await?;
    Ok(())
}

struct RestartFixture<'a> {
    program: &'a Path,
    manifest: &'a Path,
    state: &'a Path,
    nats_address: &'a str,
    terminal_signer: &'a Path,
    terminal_trust: &'a Path,
    max_leases: Option<NonZeroU16>,
}

async fn restart_cleanup_scope(
    client: &Client,
    signer: &DispatchSigner,
    fixture: RestartFixture<'_>,
    identity: &Value,
    owner: &VerbScope,
    foreign: &VerbScope,
) -> Result<()> {
    let RestartFixture {
        program,
        manifest,
        state,
        nats_address,
        terminal_signer,
        terminal_trust,
        max_leases,
    } = fixture;
    let assignment: trogon_sandbox_contract::LeaseAttemptIdentity = serde_json::from_value(identity.clone())?;
    let worker = &assignment.target.worker_id;
    let mut heartbeats = client
        .subscribe(subjects::worker_heartbeat(ProviderKind::DarwinVm, worker))
        .await?;
    trogon_nats::test_support::confirm_subscribed(client).await?;
    let mut command = tokio::process::Command::new(program);
    public_stack::nats_role_fixture::worker_connection(&mut command, nats_address)?;
    apply_test_max_leases(&mut command, max_leases);
    let mut process = command
        .kill_on_drop(true)
        .arg("--manifest")
        .arg(manifest)
        .arg("--state-dir")
        .arg(state)
        .arg("--worker-id")
        .arg(worker.as_str())
        .arg("--terminal-signer-file")
        .arg(terminal_signer)
        .env_remove("TROGON_SANDBOX_WASM_BOOT_DIAGNOSTICS")
        .env("SANDBOX_WORKER_AUTHORITY", "off")
        .env("SANDBOX_DISPATCH_VERIFY", "require")
        .env("SANDBOX_FENCE_EPOCH", "require")
        .env("SANDBOX_DISPATCH_FENCE_FILE", state.join("restart-fence"))
        .env(
            "SANDBOX_DISPATCH_PUBLIC_KEYS",
            format!("{}:{}", signer.key_id(), signer.public_key_b64()),
        )
        .stdin(Stdio::null())
        .spawn()?;
    let exercise = async {
        tokio::time::timeout(Duration::from_secs(30), heartbeats.next())
            .await?
            .context("restarted worker did not heartbeat")?;
        let request = json!({"identity":identity,"intent":"purge"});
        let response = verb(
            client,
            signer,
            &subjects::worker_cleanup(ProviderKind::DarwinVm, worker),
            &request,
            foreign,
        )
        .await?;
        let request = serde_json::from_value(request)?;
        ensure!(
            serde_json::from_value::<trogon_sandbox_contract::ProviderCleanupResponse>(response)?
                == trogon_sandbox_protocol::refused_cleanup(&request),
            "foreign tenant cleanup was accepted after restart"
        );
        let query = TerminalQuery {
            tenant: owner.tenant.clone(),
            identity: assignment.clone(),
        };
        let status_subject = subjects::worker_terminal_status(worker);
        let response = verb(client, signer, &status_subject, &serde_json::to_value(&query)?, owner).await?;
        let receipt: TerminalReceipt = serde_json::from_value(response)?;
        ensure!(
            TerminalTrust::load(terminal_trust)?.verify(&query, receipt) == Some(TerminalReason::WorkerStopped),
            "owning tenant could not verify its retained terminal record"
        );
        let foreign_query = TerminalQuery {
            tenant: foreign.tenant.clone(),
            identity: assignment.clone(),
        };
        let response = verb(
            client,
            signer,
            &status_subject,
            &serde_json::to_value(&foreign_query)?,
            foreign,
        )
        .await?;
        ensure!(response.is_null(), "foreign tenant read the retained terminal record");
        Ok(())
    }
    .await;
    process.kill().await?;
    exercise
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "The conformance harness reports each failed check before returning its aggregate failure."
    )
)]
fn report_conformance_failure(failure: &impl std::fmt::Display) {
    eprintln!("Darwin provider conformance failed: {failure}");
}

#[cfg(test)]
#[path = "support/fixture_capacity_tests.rs"]
mod fixture_capacity_tests;
