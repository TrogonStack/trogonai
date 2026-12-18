//! Whether the local Docker daemon can set a CPU limit, for the few tests whose leases ask for a CPU size.
//!
//! On a daemon without the CPU CFS scheduler or the cgroup `cpu` controller, as on some rootless Docker hosts, the
//! worker runs containers without a CPU limit and refuses leases that ask for `vcpu_millis`. A test whose leases are
//! sized cannot run there, so it calls [`engine_enforces_cpu_limit`] first and returns when it is `false`.

use trogon_sandbox_providers::{BollardEngine, DockerEngine as _};

/// Whether this daemon can set a CPU limit, using the worker's own startup probe. Prints `skipped:` and returns
/// `false` when it cannot; any other probe failure is an error, so a broken daemon still fails the test.
pub async fn engine_enforces_cpu_limit() -> anyhow::Result<bool> {
    let enforced = BollardEngine::connect()?.enforces_cpu_limit().await?;
    if !enforced {
        eprintln!("skipped: this daemon cannot set a CPU limit (no CPU CFS scheduler or cgroup cpu controller)");
    }
    Ok(enforced)
}
