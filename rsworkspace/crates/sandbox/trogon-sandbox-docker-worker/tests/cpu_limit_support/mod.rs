//! Whether the local Docker daemon accepts a CPU limit, for tests that start containers through the worker.
//!
//! The worker asks for a CPU limit (`NanoCPUs`) on every container it creates. A daemon without the CPU CFS scheduler
//! or the cgroup `cpu` controller, as on some rootless Docker hosts, refuses all of them, so a test that goes through
//! the worker cannot run there. Those tests call [`engine_enforces_cpu_limit`] first and return when it is `false`.
//!
//! The same probe is in `src/support_tests.rs` for the unit tests; integration binaries cannot reach it.
//!
//! The daemon validates the limit before it looks up the image, so the probe names an image that does not exist: it
//! pulls nothing and creates nothing, and "no such image" means the limit was accepted.
#![allow(dead_code, reason = "shared test support; every binary uses a different subset")]

use bollard::models::{ContainerCreateBody, HostConfig};
use bollard::query_parameters::CreateContainerOptions;
use tokio::sync::OnceCell;
use trogon_sandbox_providers::BollardEngine;

/// Whether this daemon accepts a CPU limit. Prints `skipped:` and returns `false` when it refuses one for lack of CPU
/// CFS support. Any other failure is an error, so a broken daemon still fails the test.
pub async fn engine_enforces_cpu_limit() -> anyhow::Result<bool> {
    static PROBE: OnceCell<bool> = OnceCell::const_new();
    PROBE.get_or_try_init(probe).await.copied()
}

async fn probe() -> anyhow::Result<bool> {
    let body = ContainerCreateBody {
        image: Some("cpu-limit-probe.invalid/absent:none".to_string()),
        host_config: Some(HostConfig {
            nano_cpus: Some(1_000_000_000),
            ..Default::default()
        }),
        ..Default::default()
    };
    match BollardEngine::connect()?
        .client()
        .create_container(None::<CreateContainerOptions>, body)
        .await
    {
        Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => Ok(true),
        Err(bollard::errors::Error::DockerResponseServerError { message, .. }) if message.contains("NanoCPUs") => {
            eprintln!("skipped: this daemon cannot set a CPU limit (no CPU CFS scheduler or cgroup cpu controller)");
            Ok(false)
        }
        Err(error) => Err(error.into()),
        Ok(created) => anyhow::bail!("the CPU limit probe created container {}", created.id),
    }
}
