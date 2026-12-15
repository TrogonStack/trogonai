//! Opt-in schedule for purging settled Board task claims.
//!
//! ADR 0029 keeps purges out of the command path: a deployment turns this job
//! on and chooses the retention window. Unset, nothing is purged.

use std::env::VarError;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use board_runtime::tasks::TaskQueue;

use crate::constants::{TASK_CLAIM_RETENTION_INTERVAL, TASK_CLAIM_RETENTION_SECS};

/// Parses the retention window, or `None` when the job is not enabled.
pub(super) fn window(value: Result<String, VarError>) -> Result<Option<Duration>> {
    let value = match value {
        Ok(value) => value,
        Err(VarError::NotPresent) => return Ok(None),
        Err(error) => return Err(error).context(TASK_CLAIM_RETENTION_SECS),
    };
    let seconds: u64 = value
        .trim()
        .parse()
        .with_context(|| format!("{TASK_CLAIM_RETENTION_SECS} must be a whole number of seconds"))?;
    ensure!(seconds > 0, "{TASK_CLAIM_RETENTION_SECS} must be greater than zero");
    Ok(Some(Duration::from_secs(seconds)))
}

/// Purges won claims older than `retain_for` on a fixed interval.
pub(super) async fn run(queue: &TaskQueue<'_>, retain_for: Option<Duration>) {
    let Some(retain_for) = retain_for else {
        return std::future::pending().await;
    };
    let mut clock = tokio::time::interval(TASK_CLAIM_RETENTION_INTERVAL);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        clock.tick().await;
        match queue.purge_settled_claims_tenant(retain_for).await {
            Ok(report) if report.purged > 0 => {
                tracing::info!(purged = report.purged, retained = report.retained, "task claims purged");
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "task claim retention will retry"),
        }
    }
}

#[cfg(test)]
mod tests;
