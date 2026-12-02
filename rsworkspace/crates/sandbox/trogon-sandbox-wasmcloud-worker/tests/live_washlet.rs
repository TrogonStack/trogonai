#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The worker's host path against a real `wash host` over NATS: the real composer, registry push,
//! `NatsHostControl` placement, ingress invoke and stop. The registry is the one the host pulls
//! from; it is not the host's NATS.
//!
//! Needs a `nats-server`, a `wash host` on it, a registry the host can pull from, and
//! `target/components` (`mise run sandbox:wasmcloud-runner`). Configure with:
//! - `WASHLET_NATS_URL` (default `nats://127.0.0.1:4222`)
//! - `WASHLET_HOST_GROUP` (default `default`), the `--host-group` the host was started with
//! - `WASHLET_INGRESS_URL` (default `http://127.0.0.1:8080`), the host's `--http-addr`
//! - `WASHLET_REGISTRY` (default `oci.localhost:8200`)
//! - `WASHLET_HOST_PID`, required by the CPU behavior tests
//!
//! Run with: `cargo test -p trogon-sandbox-wasmcloud-worker --test live_washlet -- --ignored
//! --nocapture --test-threads=1`. Every workload is stopped and every image deleted before a test
//! returns. Run the CPU tests on a dedicated wash host that can be restarted after the suite.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use trogon_sandbox_wasmcloud_worker::{
    ComposedComponent, Composer, GuestAdmission, HostControl, ImageRetirer, InvokeError, Invoker, MemoryCap,
    NatsHostControl, Publisher, RegistryImageRetirer, RunExit, RunnerArtifacts, WorkloadName, WorkloadRenderInput,
    WorkloadState,
};

const NAMESPACE: &str = "trogon-sandbox-p4";
const WORKER: &str = "p4-live-worker";
const HELLO: &[u8] = include_bytes!("fixtures/hello-guest.wasm");
/// The runner, stdio capture and the bulk guest composed with no memory cap, so it can reach for
/// the host's own limits.
const BULK: &[u8] = include_bytes!("fixtures/composed-bulk.wasm");

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

struct Stack {
    control: NatsHostControl<async_nats::Client>,
    publisher: Publisher,
    images: RegistryImageRetirer,
    invoker: Invoker,
    ingress: String,
    registry: String,
}

struct Placed {
    name: String,
    host: String,
    token: String,
    repository: String,
}

async fn stack() -> Stack {
    let nats = async_nats::connect(env_or("WASHLET_NATS_URL", "nats://127.0.0.1:4222"))
        .await
        .expect("nats-server is running");
    let control = NatsHostControl::discovered(
        nats,
        WORKER,
        env_or("WASHLET_HOST_GROUP", "default"),
        Duration::from_secs(30),
    )
    .await
    .expect("subscribes to heartbeats");
    let registry = env_or("WASHLET_REGISTRY", "oci.localhost:8200");
    Stack {
        control,
        publisher: Publisher::new(registry.clone()),
        images: RegistryImageRetirer::new(&registry).expect("retirer"),
        invoker: Invoker::new().expect("client"),
        ingress: env_or("WASHLET_INGRESS_URL", "http://127.0.0.1:8080"),
        registry,
    }
}

impl Stack {
    async fn start(
        &self,
        lease: &str,
        component: &ComposedComponent,
        env: &[(&str, &str)],
        memory_mib: u32,
        allowed_hosts: &[String],
    ) -> Placed {
        let name = WorkloadName::for_attempt(lease, "1").to_string();
        let repository = format!("trogon-sandbox/{name}");
        let image = self.publisher.publish(&repository, component).await.expect("publish");
        let env: BTreeMap<String, String> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let token = format!("token-{lease}");
        let input = WorkloadRenderInput {
            namespace: NAMESPACE,
            worker_id: WORKER,
            lease_id: lease,
            attempt: "1",
            image: image.reference(),
            env: &env,
            run_token: &token,
            ingress_domain: "localhost",
            allow_unsigned: true,
            memory_mib: NonZeroU32::new(memory_mib).expect("non-zero"),
            allowed_hosts,
        };
        self.control.apply(&input).await.expect("the host starts the workload");
        Placed {
            host: input.ingress_host(),
            name,
            token,
            repository,
        }
    }

    async fn stop(&self, placed: &Placed) {
        self.control.delete(NAMESPACE, &placed.name).await.expect("stop");
        let _ = self.images.retire(&placed.repository).await;
    }

    async fn run(
        &self,
        placed: &Placed,
        deadline: Duration,
    ) -> Result<trogon_sandbox_wasmcloud_worker::RunOutcome, InvokeError> {
        self.invoker
            .run(&self.ingress, &placed.host, &placed.token, deadline)
            .await
    }
}

/// Cumulative CPU seconds of the host process, from `ps`.
fn host_cpu_seconds() -> Option<f64> {
    let pid = std::env::var("WASHLET_HOST_PID").ok()?;
    let out = std::process::Command::new("ps")
        .args(["-o", "cputime=", "-p", &pid])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let (minutes, seconds) = text.split_once(':')?;
    Some(minutes.parse::<f64>().ok()? * 60.0 + seconds.parse::<f64>().ok()?)
}

/// CPU seconds the host burned over the next `window`, so a spinning guest shows as about `window`.
async fn cpu_over(window: Duration) -> Option<f64> {
    let before = host_cpu_seconds()?;
    tokio::time::sleep(window).await;
    Some(host_cpu_seconds()? - before)
}

fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.lines().last().unwrap_or_default().to_string()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires wash host and nats-server"]
async fn a_guest_runs_end_to_end_through_the_nats_control() {
    let components = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/components/sandbox-wasmcloud");
    let artifacts = RunnerArtifacts::load(&components)
        .await
        .expect("build the components first: mise run sandbox:wasmcloud-runner");
    let stack = stack().await;
    let admitted = GuestAdmission::admit(HELLO.to_vec()).expect("admissible");
    let capped = MemoryCap::from_mib(NonZeroU32::new(64).expect("non-zero"))
        .apply(&admitted)
        .expect("capped");
    let composed = Composer::new(artifacts).compose(&capped).expect("composes");

    let placed = stack
        .start("p4-e2e", &composed, &[("GUEST_VAR", "live")], 64, &[])
        .await;
    let entry = stack
        .control
        .get(NAMESPACE, &placed.name)
        .await
        .expect("status")
        .expect("present");
    assert_eq!(entry.status.state, WorkloadState::Running);
    let outcome = stack
        .run(&placed, Duration::from_secs(30))
        .await
        .expect("the guest runs");
    stack.stop(&placed).await;

    assert_eq!(outcome.exit, RunExit::Ok);
    assert_eq!(
        String::from_utf8_lossy(&outcome.stdout),
        "hello from guest\nGUEST_VAR=live\n"
    );
    assert!(
        stack
            .control
            .get(NAMESPACE, &placed.name)
            .await
            .expect("status")
            .is_none(),
        "the stopped workload is gone"
    );
    println!(
        "FINDING registry {}: image {} deleted after the run",
        stack.registry, placed.repository
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires wash host and nats-server"]
async fn probe_memory_limit_mb_with_no_memory_cap() {
    let stack = stack().await;
    let composed = ComposedComponent::from_validated(BULK.to_vec());
    let placed = stack
        .start("p4-mem", &composed, &[("GUEST_MODE", "mem")], 64, &[])
        .await;
    let result = stack.run(&placed, Duration::from_secs(60)).await;
    stack.stop(&placed).await;
    let outcome = result.expect("the uncapped guest runs");
    assert_eq!(outcome.exit, RunExit::Ok);
    assert_eq!(tail(&outcome.stdout), "reached 512 MiB");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires wash host and nats-server"]
async fn probe_stop_and_disconnect_against_a_spinning_guest() {
    let stack = Arc::new(stack().await);
    let idle = cpu_over(Duration::from_secs(2))
        .await
        .expect("WASHLET_HOST_PID must name the dedicated wash host");
    let composed = ComposedComponent::from_validated(BULK.to_vec());

    // Stop.
    let placed = stack
        .start("p4-spin-stop", &composed, &[("GUEST_MODE", "spin8")], 64, &[])
        .await;
    let invoke = tokio::spawn({
        let (stack, host, token) = (stack.clone(), placed.host.clone(), placed.token.clone());
        async move {
            stack
                .invoker
                .run(&stack.ingress, &host, &token, Duration::from_secs(120))
                .await
                .map(|_| ())
        }
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let spinning = cpu_over(Duration::from_secs(2)).await;
    stack
        .control
        .delete(NAMESPACE, &placed.name)
        .await
        .expect("stop is acknowledged");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let after_stop = cpu_over(Duration::from_secs(2)).await;
    assert_spinning("before stop", spinning, idle);
    assert_spinning("after stop", after_stop, idle);
    invoke.abort();
    let _ = stack.images.retire(&placed.repository).await;
    tokio::time::sleep(Duration::from_secs(4)).await;

    // Disconnect, with the workload still placed.
    let placed = stack
        .start("p4-spin-drop", &composed, &[("GUEST_MODE", "spin8")], 64, &[])
        .await;
    let invoke = tokio::spawn({
        let (stack, host, token) = (stack.clone(), placed.host.clone(), placed.token.clone());
        async move {
            stack
                .invoker
                .run(&stack.ingress, &host, &token, Duration::from_secs(120))
                .await
                .map(|_| ())
        }
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let spinning = cpu_over(Duration::from_secs(2)).await;
    invoke.abort();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let after_disconnect = cpu_over(Duration::from_secs(2)).await;
    stack.stop(&placed).await;
    assert_spinning("before disconnect", spinning, idle);
    assert_spinning("after disconnect", after_disconnect, idle);
    tokio::time::sleep(Duration::from_secs(4)).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires wash host and nats-server"]
async fn probe_allowed_hosts_denial() {
    let stack = stack().await;
    let composed = ComposedComponent::from_validated(BULK.to_vec());
    let placed = stack
        .start("p4-egress-denied", &composed, &[("GUEST_MODE", "egress")], 64, &[])
        .await;
    let result = stack.run(&placed, Duration::from_secs(30)).await;
    stack.stop(&placed).await;
    let outcome = result.expect("the guest reports the host's denial");
    assert_eq!(outcome.exit, RunExit::Err);
    assert!(tail(&outcome.stderr).contains("HttpRequestDenied"), "{outcome:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires wash host and nats-server"]
async fn probe_the_per_invocation_timeout() {
    let stack = stack().await;
    let composed = ComposedComponent::from_validated(BULK.to_vec());

    let idle = cpu_over(Duration::from_secs(2))
        .await
        .expect("WASHLET_HOST_PID must name the dedicated wash host");
    let placed = stack
        .start("p4-slow", &composed, &[("GUEST_MODE", "spin8")], 64, &[])
        .await;
    let started = Instant::now();
    let result = stack.run(&placed, Duration::from_secs(3)).await;
    let elapsed = started.elapsed();
    let after = cpu_over(Duration::from_secs(2)).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    stack.stop(&placed).await;
    assert!(matches!(result, Err(InvokeError::TimedOut)), "{result:?}");
    assert!(elapsed >= Duration::from_secs(3), "{elapsed:?}");
    assert_spinning("after invocation deadline", after, idle);
}

fn assert_spinning(stage: &str, cpu_seconds: Option<f64>, idle: f64) {
    let cpu_seconds = cpu_seconds.expect("wash host CPU time");
    assert!(
        cpu_seconds >= idle + 0.25,
        "{stage}: {cpu_seconds} CPU seconds versus {idle} at idle"
    );
}
