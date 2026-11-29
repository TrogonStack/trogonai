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
use bollard::models::ContainerInspectResponse;
use tracing::warn;

/// Whether a teardown waits for the container to disappear or only to stop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Removal {
    /// Wait until Docker no longer knows the container.
    Confirm,
    /// Wait until the container has stopped, then finish removal in the background.
    Defer,
}

/// How long the background step waits for a stopped container to disappear.
pub(super) const DEFERRED_REMOVAL_TIMEOUT: Duration = Duration::from_secs(300);
const DEFERRED_REMOVAL_POLL: Duration = Duration::from_millis(250);
const STOP_POLL: Duration = Duration::from_millis(50);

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

/// Waits up to `limit` until `container_id` is gone or stopped.
pub(super) async fn confirm_stopped(docker: &Docker, container_id: &str, limit: Duration) -> anyhow::Result<()> {
    let confirmation = async {
        loop {
            match docker.inspect_container(container_id, None).await {
                Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => return Ok(()),
                Ok(inspected) => {
                    if stopped(container_id, &inspected)? {
                        return Ok(());
                    }
                }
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
    let absent = async {
        loop {
            match docker.inspect_container(container_id, None).await {
                Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => return,
                Ok(_) => {}
                Err(error) => warn!(container_id, %error, "deferred container removal could not inspect"),
            }
            tokio::time::sleep(DEFERRED_REMOVAL_POLL).await;
        }
    };
    tokio::time::timeout(limit, absent).await.is_ok()
}

#[cfg(test)]
mod tests {
    use bollard::models::ContainerState;

    use super::*;

    fn inspected(id: &str, state: ContainerState) -> ContainerInspectResponse {
        ContainerInspectResponse {
            id: Some(id.to_string()),
            state: Some(state),
            ..Default::default()
        }
    }

    #[test]
    fn an_exited_container_is_stopped() -> anyhow::Result<()> {
        let state = ContainerState {
            running: Some(false),
            ..Default::default()
        };
        assert!(stopped("c1", &inspected("c1", state))?);
        Ok(())
    }

    #[test]
    fn a_running_paused_or_restarting_container_is_not_stopped() -> anyhow::Result<()> {
        for state in [
            ContainerState {
                running: Some(true),
                ..Default::default()
            },
            ContainerState {
                running: Some(true),
                paused: Some(true),
                ..Default::default()
            },
            ContainerState {
                running: Some(false),
                restarting: Some(true),
                ..Default::default()
            },
            ContainerState::default(),
        ] {
            assert!(!stopped("c1", &inspected("c1", state))?);
        }
        Ok(())
    }

    #[test]
    fn another_container_identity_is_refused() {
        let state = ContainerState {
            running: Some(false),
            ..Default::default()
        };
        assert!(stopped("c1", &inspected("c2", state)).is_err());
    }
}
