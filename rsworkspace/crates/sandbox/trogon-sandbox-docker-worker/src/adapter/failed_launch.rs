use anyhow::Context;
use async_trait::async_trait;
use trogon_sandbox_contract::{ExecutionId, LeaseError};
use trogon_sandbox_protocol::{FailedLaunchRecords, LaunchFailure, settle_failed_launch};
use trogon_sandbox_providers::BoundedDocker;

use super::command_custody::{Custody, Phase, Stored};
use super::constants::{STOP_POLL_INTERVAL, WITHDRAW_LIMIT};
use super::supervised_exec::Controller;
use super::{DockerWorkerProvider, ExecutionState};

fn unrecorded(error: anyhow::Error) -> LeaseError {
    LeaseError::Backend {
        message: error.to_string(),
    }
}

#[async_trait]
impl FailedLaunchRecords for Custody {
    type Stored = Stored;

    fn is_canceled(stored: &Stored) -> bool {
        stored.record.phase == Phase::Canceled
    }

    async fn end(&self, stored: &Stored) -> Result<bool, LeaseError> {
        Ok(self.end_failed(stored).await.map_err(unrecorded)?.is_some())
    }

    async fn reload(&self, stored: &Stored) -> Result<Stored, LeaseError> {
        self.load(&stored.record.owner, &stored.record.launch_key)
            .await
            .and_then(|stored| stored.context("command custody record is missing"))
            .map_err(unrecorded)
    }
}

impl DockerWorkerProvider {
    /// Ends a launch that failed after it was reserved: stops its supervisor, and once nothing of it is left, records
    /// that and forgets the execution.
    pub(super) async fn end_failed_launch(
        &self,
        reserved: Stored,
        execution_id: &ExecutionId,
        controller: &Controller,
        failure: LeaseError,
    ) -> LeaseError {
        let failure = self.withdraw_launch(execution_id, controller, failure).await;
        if matches!(failure, LaunchFailure::NothingLeft(_)) {
            // Its name is free again, whether or not the record can be written.
            self.processes.lock().await.remove(execution_id);
            match settle_failed_launch(&self.command_custody, reserved).await {
                Ok(()) => {
                    self.controlled_executions.lock().await.remove(execution_id);
                    self.executions.lock().await.remove(execution_id);
                    self.launches.lock().await.remove(execution_id);
                }
                // The record keeps its phase. A cancellation still settles a bound launch from what its supervisor
                // reported, and answers that a preparing one is pending.
                Err(error) => {
                    tracing::warn!(%execution_id, %error, "could not record that a command launch failed");
                }
            }
        }
        failure.into()
    }

    /// Closes the supervisor's input. One that was not told to release its command then ends without starting it.
    async fn withdraw_launch(
        &self,
        execution_id: &ExecutionId,
        controller: &Controller,
        failure: LeaseError,
    ) -> LaunchFailure {
        controller.close();
        let left_nothing = tokio::time::timeout(WITHDRAW_LIMIT, self.launch_left_nothing(execution_id, controller))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the supervisor did not end in time")))
            .unwrap_or_else(|error| {
                tracing::warn!(%execution_id, %error, "could not withdraw a failed command launch");
                false
            });
        if left_nothing {
            LaunchFailure::NothingLeft(failure)
        } else {
            LaunchFailure::Unproven(failure)
        }
    }

    async fn launch_left_nothing(&self, execution_id: &ExecutionId, controller: &Controller) -> anyhow::Result<bool> {
        let collector = match self.executions.lock().await.get(execution_id) {
            Some(ExecutionState::Running { task, .. }) => task.clone(),
            _ => None,
        };
        if let Some(collector) = collector {
            collector.join().await;
        }
        if let Some(completion) = controller.completion() {
            return Ok(!completion.released);
        }
        if controller.release_attempted() {
            return Ok(false);
        }
        let exec_id = match self.executions.lock().await.get(execution_id) {
            Some(ExecutionState::Running { exec_id, .. }) => exec_id.clone(),
            _ => None,
        };
        // Without an exec nothing was ever started. An exec that did not start in time may still do so later, but its
        // input is gone by then, so it ends like any other supervisor that was never told to release its command.
        let Some(exec_id) = exec_id else {
            return Ok(true);
        };
        loop {
            match self.docker.bounded_inspect_exec(&exec_id).await {
                Ok(exec) if exec.running == Some(false) => return Ok(true),
                Ok(_) => tokio::time::sleep(STOP_POLL_INTERVAL).await,
                Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => return Ok(true),
                Err(error) => return Err(error).context("inspect the supervisor of a failed launch"),
            }
        }
    }
}
