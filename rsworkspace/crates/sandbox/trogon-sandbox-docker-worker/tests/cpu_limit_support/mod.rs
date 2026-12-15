//! Whether the local Docker daemon accepts a CPU limit, for tests that start containers through the worker.
//!
//! The worker asks for a CPU limit (`NanoCPUs`) on every container it creates. A daemon without the CPU CFS scheduler
//! or the cgroup `cpu` controller, as on some rootless Docker hosts, refuses all of them, so a test that goes through
//! the worker cannot run there. Those tests call [`engine_enforces_cpu_limit`] first and return when it is `false`.
//!
//! The same probe is in `src/support_tests.rs` for the unit tests; integration binaries cannot reach it.
#![allow(dead_code, reason = "shared test support; every binary uses a different subset")]

use bollard::models::{ContainerCreateBody, HostConfig};
use bollard::query_parameters::CreateContainerOptions;
use tokio::sync::OnceCell;
use trogon_sandbox_providers::{BollardEngine, DockerEngine};

const PROBE_IMAGE: &str = "alpine:3.20";

/// Whether this daemon creates a container with a CPU limit. Prints `skipped:` and returns `false` when it refuses
/// one for lack of CPU CFS support. Any other failure is an error, so a broken daemon still fails the test.
pub async fn engine_enforces_cpu_limit() -> anyhow::Result<bool> {
    static PROBE: OnceCell<bool> = OnceCell::const_new();
    PROBE.get_or_try_init(probe).await.copied()
}

async fn probe() -> anyhow::Result<bool> {
    let engine = BollardEngine::connect()?;
    engine.ensure_image(PROBE_IMAGE).await?;
    let body = ContainerCreateBody {
        image: Some(PROBE_IMAGE.to_string()),
        host_config: Some(HostConfig {
            nano_cpus: Some(1_000_000_000),
            ..Default::default()
        }),
        ..Default::default()
    };
    match engine
        .client()
        .create_container(None::<CreateContainerOptions>, body)
        .await
    {
        Ok(created) => {
            // The answer is in; a leftover created-only container must not fail an unrelated test.
            if let Err(error) = engine.remove(&created.id).await {
                eprintln!("warning: could not remove CPU probe container {}: {error}", created.id);
            }
            Ok(true)
        }
        Err(bollard::errors::Error::DockerResponseServerError { message, .. }) if message.contains("NanoCPUs") => {
            eprintln!("skipped: this daemon cannot set a CPU limit (no CPU CFS scheduler or cgroup cpu controller)");
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}
