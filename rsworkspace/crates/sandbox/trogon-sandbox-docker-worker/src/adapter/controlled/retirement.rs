//! Owner-side retirement of a strong launch whose guest destroyed its supervisor.
//!
//! A guest with the container's own uid can SIGKILL the supervisor helper, so hard cancellation cannot rely on
//! the supervisor's cooperation alone. When that happens the worker takes over and retires exactly the family
//! the supervisor would have: the pinned root, every process carrying the execution marker, and every
//! descendant of those, re-censused until none remains. The takeover runs only after the pinned helper is
//! proven gone; while the supervisor lives, its own subreaper retirement stays the only authority.

use super::*;

use crate::adapter::constants::{HELPER_IDENTITY_SCRIPT, KILL_APPEAR_LIMIT, SIGNAL_EXEC_USER};
use crate::adapter::exec_outcome::{FamilyMember, SignalOutcome};
use trogon_sandbox_contract::{CommandOutput, CommandTimeoutStatus, LeaseId, OutputTruncation};

/// The outcome of an owner-side retirement of a destroyed custody.
pub(super) enum DestroyedCustody {
    /// The destroyed launch ended as canceled, its exact native family proven absent.
    Settled(Box<Record>),
    /// The supervisor is intact, or its destruction is unproven; the caller keeps its pending answer.
    Intact,
}

/// Whether the supervisor helper a custody record pinned is still the same live process.
enum HelperIdentity {
    Alive,
    Gone,
    Unknown,
}

impl DockerWorkerProvider {
    /// Retires the exact native family of a strong launch whose supervisor the guest destroyed.
    ///
    /// The family is the execution's marker family — the pinned root, every process carrying the execution
    /// marker, and every descendant of those — the same census the ordinary kill path signals, so an unrelated
    /// command such as another lease's sentinel is never touched. A family proven absent settles the custody
    /// record as canceled and the execution as a hard-canceled command; a survivor or an unreadable census
    /// proves nothing and leaves the custody unsettled.
    pub(super) async fn retire_destroyed_custody(
        &self,
        stored: &Stored,
        execution_id: &ExecutionId,
        native: &NativeIdentity,
    ) -> DestroyedCustody {
        let owner = &stored.record.owner;
        let container_id = owner.container_id.clone();
        match self.helper_identity(&container_id, native).await {
            HelperIdentity::Alive | HelperIdentity::Unknown => return DestroyedCustody::Intact,
            HelperIdentity::Gone => {}
        }
        let exec_id = {
            let mut executions = self.executions.lock().await;
            let Some(state) = executions.get_mut(execution_id) else {
                return DestroyedCustody::Intact;
            };
            if state.lease_id() != &owner.lease_id {
                return DestroyedCustody::Intact;
            }
            let Some(exec_id) = state.exec_id().map(str::to_owned) else {
                return DestroyedCustody::Intact;
            };
            // Seed the census with the pinned root so a reused PID can never redirect the kill.
            let root = FamilyMember {
                pid: native.root_pid,
                start_time: native.root_start_time,
            };
            let mut family = state.family().to_vec();
            if !family.contains(&root) {
                family.push(root);
            }
            state.set_family(family);
            exec_id
        };
        match Self::signal_exec(
            &self.docker,
            &container_id,
            &exec_id,
            &self.executions,
            execution_id,
            UnixSignal::Kill,
            KILL_APPEAR_LIMIT,
        )
        .await
        {
            SignalOutcome::Signaled | SignalOutcome::Gone(_) => {}
            SignalOutcome::Uncertain(_) => return DestroyedCustody::Intact,
        }
        match self.command_custody.end_destroyed(stored).await {
            Ok(Some(ended)) => {
                self.record_destroyed_completion(execution_id, &owner.lease_id, &container_id)
                    .await;
                DestroyedCustody::Settled(Box::new(ended.record))
            }
            _ => DestroyedCustody::Intact,
        }
    }

    async fn helper_identity(&self, container_id: &str, native: &NativeIdentity) -> HelperIdentity {
        let script = vec![
            "sh".to_owned(),
            "-c".to_owned(),
            HELPER_IDENTITY_SCRIPT.to_owned(),
            "sh".to_owned(),
            native.helper_pid.to_string(),
            native.helper_start_time.to_string(),
        ];
        match Self::exec_collect(
            &self.docker,
            container_id,
            script,
            None,
            &BTreeMap::new(),
            ExecStdin::None,
            Some(SIGNAL_EXEC_USER),
            None,
            None,
            OutputRetention::Buffer,
        )
        .await
        {
            Ok(output) if output.exit_code == 0 => HelperIdentity::Alive,
            Ok(_) => HelperIdentity::Gone,
            Err(_) => HelperIdentity::Unknown,
        }
    }

    /// Records the completion of a launch the takeover retired: its family is absent, so the command answers as a
    /// hard-canceled execution, the same exit convention the supervisor's own absence receipt produces.
    async fn record_destroyed_completion(&self, execution_id: &ExecutionId, lease_id: &LeaseId, container_id: &str) {
        let mut executions = self.executions.lock().await;
        let Some(state) = executions.get_mut(execution_id) else {
            return;
        };
        if state.lease_id() != lease_id {
            return;
        }
        let exec_id = state.exec_id().map(str::to_owned);
        *state = ExecutionState::Completed {
            lease_id: lease_id.clone(),
            exec_id,
            container_id: container_id.to_owned(),
            family: Vec::new(),
            output: CommandOutput {
                exit_code: 128 + 9,
                stdout: Vec::new(),
                stderr: Vec::new(),
                timed_out: CommandTimeoutStatus::WithinDeadline,
                truncated: OutputTruncation::Complete,
            },
        };
    }
}
