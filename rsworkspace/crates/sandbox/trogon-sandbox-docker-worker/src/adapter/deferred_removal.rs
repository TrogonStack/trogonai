//! Lets a targeted cleanup answer once its container has stopped, and finishes
//! the removal afterwards.
//!
//! Docker removes a killed lease container on its own (`auto_remove`), but on
//! a saturated host that took more than 12 s. Nothing a stopped container held
//! needs that removal: its processes are gone, so its CPU and memory are free,
//! and its mount namespace went with them. A targeted cleanup therefore reports
//! `Cleaned` once the container is no longer running. The wait for it to
//! disappear, and the steps that follow it (dropping its native custody entry
//! and unmounting its FUSE handles), run in the background.

use std::time::Duration;

use bollard::Docker;
use bollard::errors::Error;
use bollard::models::ContainerInspectResponse;
use tracing::warn;
use trogon_sandbox_providers::BoundedDocker;
use trogon_sandbox_providers::is_missing_container;

use super::{DEFERRED_REMOVAL_POLL, STOP_POLL};

/// Whether a teardown waits for the container to disappear or only to stop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Removal {
    /// Wait until Docker no longer knows the container.
    Confirm,
    /// Wait until the container has stopped, then finish removal in the background.
    Defer,
}

/// Whether an inspection shows `container_id` with no process running in it.
/// A paused container is still running, and a restarting one is about to be.
pub(super) fn stopped(container_id: &str, inspected: &ContainerInspectResponse) -> anyhow::Result<bool> {
    anyhow::ensure!(
        inspected.id.as_deref() == Some(container_id),
        "container cleanup inspection returned another identity"
    );
    let Some(state) = inspected.state.as_ref() else {
        return Ok(false);
    };
    Ok(state.running == Some(false) && state.restarting != Some(true))
}

/// Whether an inspection failed only because the engine described the container with a value bollard does not know.
///
/// Podman reports `"Status":"stopping"` while it stops a container, and bollard then rejects the whole reply. Such a
/// container is still there and must not count as stopped: Podman already says `"Running":false` while its process is
/// alive.
pub(super) fn in_unknown_state(error: &Error) -> bool {
    matches!(error, Error::JsonDataError { message, .. } if message.starts_with("unknown variant"))
}

/// Whether the engine no longer knows `container_id`.
pub(super) async fn absent(docker: &Docker, container_id: &str) -> anyhow::Result<bool> {
    match docker.bounded_inspect_container(container_id, None).await {
        Err(error) if is_missing_container(&error, container_id) => Ok(true),
        Err(error) if in_unknown_state(&error) => Ok(false),
        Ok(container) => {
            anyhow::ensure!(
                container.id.as_deref() == Some(container_id),
                "container cleanup inspection returned another identity"
            );
            Ok(false)
        }
        Err(error) => Err(anyhow::Error::new(error).context("container absence could not be confirmed")),
    }
}

/// Waits up to `limit` until `container_id` is gone or stopped.
pub(super) async fn confirm_stopped(docker: &Docker, container_id: &str, limit: Duration) -> anyhow::Result<()> {
    let confirmation = async {
        loop {
            match docker.bounded_inspect_container(container_id, None).await {
                Err(error) if is_missing_container(&error, container_id) => return Ok(()),
                Ok(inspected) => {
                    if stopped(container_id, &inspected)? {
                        return Ok(());
                    }
                }
                Err(error) if in_unknown_state(&error) => {}
                Err(error) => {
                    return Err(anyhow::Error::new(error).context("container stop could not be confirmed"));
                }
            }
            tokio::time::sleep(STOP_POLL).await;
        }
    };
    tokio::time::timeout(limit, confirmation)
        .await
        .map_err(|_| anyhow::anyhow!("container {container_id} cleanup was accepted, but it is still running"))?
}

/// Waits up to `limit` until Docker no longer knows `container_id`.
pub(super) async fn wait_until_absent(docker: &Docker, container_id: &str, limit: Duration) -> bool {
    let removed = async {
        loop {
            match absent(docker, container_id).await {
                Ok(true) => return,
                Ok(false) => {}
                Err(error) => {
                    warn!(container_id, error = %format!("{error:#}"), "deferred container removal could not inspect");
                }
            }
            tokio::time::sleep(DEFERRED_REMOVAL_POLL).await;
        }
    };
    tokio::time::timeout(limit, removed).await.is_ok()
}

#[cfg(test)]
mod tests;
