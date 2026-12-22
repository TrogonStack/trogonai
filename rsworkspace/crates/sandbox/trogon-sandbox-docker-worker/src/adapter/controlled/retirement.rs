//! Owner-side retirement of a strong launch whose guest destroyed its supervisor.
//!
//! A guest with the container's own uid can SIGKILL the supervisor helper, so hard cancellation cannot rely on
//! the supervisor's cooperation alone. When that happens the worker takes over and retires the family the
//! supervisor would have. The takeover is bound to affirmative evidence at every step:
//!
//! - The pinned helper must be **proven gone** (no such PID, a different process at that PID, or a zombie) by a
//!   probe whose every other outcome — unreadable, malformed, denied, truncated, abnormal — is unproven and
//!   keeps the cancellation pending. While the supervisor lives, its own subreaper retirement stays the only
//!   authority.
//! - The family to retire is the **reported family plus the observable one**: every member the supervisor
//!   reported holding while it lived (the root plus each descendant the kernel reparented to it as the
//!   family's subreaper — including descendants that emptied their environment and left their session), the
//!   pinned root, every process carrying the execution marker, and every descendant of those. An artifact
//!   whose probe did not affirm family reporting, or whose reports outgrew what the worker can pin, proves
//!   nothing about a family that left the observable shape, so its destroyed custody never settles.
//! - The pinned root must be **proven alive**, so the live subtree of the command is part of the census.
//! - The retirement is the execution's marker census — the tracked pins, every process carrying the
//!   execution marker, and every descendant of those — re-censused under SIGSTOP until no new member
//!   appears, then SIGKILLed until none remains. An unrelated command such as another lease's sentinel is
//!   never touched.
//!
//! What this proof cannot close, and the supervisor's own retirement can: a descendant orphaned after the
//! supervisor died (the kernel reparents it to PID 1, where no census can see it), and one orphaned in the
//! instant between its adoption by the supervisor and the supervisor's report reaching the worker. Those
//! residuals are inherent to retiring a family after its supervisor was destroyed; they are why the takeover
//! runs only when the supervisor is proven gone and the command proven alive, and why the settle below claims
//! no more than the family the supervisor reported and the census observed.

use super::*;

use crate::adapter::constants::{KILL_APPEAR_LIMIT, PINNED_IDENTITY_SCRIPT, SIGNAL_EXEC_USER};
use crate::adapter::exec_outcome::{FamilyMember, SignalOutcome};
use trogon_sandbox_contract::{CommandOutput, CommandTimeoutStatus, LeaseId, OutputTruncation};

/// The outcome of an owner-side retirement of a destroyed custody.
pub(super) enum DestroyedCustody {
    /// The destroyed launch ended as canceled, its exact native family proven absent.
    Settled(Box<Record>),
    /// The supervisor or the command is intact, or the destruction is unproven, or custody cannot prove the
    /// family absent; the caller keeps its pending answer.
    Intact,
}

/// What a validated pinned-identity probe concluded about one pinned process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PinnedIdentity {
    /// The pinned PID is still that exact live process.
    Alive,
    /// Affirmative evidence the pinned process is gone: no such PID, a different process at that PID, or a
    /// zombie.
    Gone,
    /// The probe's outcome proves nothing.
    Unknown,
}

impl DockerWorkerProvider {
    /// Retires the exact native family of a strong launch whose supervisor the guest destroyed, and settles it
    /// as canceled only when absence is proven. See the [module](self) documentation for the evidence every
    /// step requires and for the residuals the proof cannot close.
    pub(super) async fn retire_destroyed_custody(
        &self,
        stored: &Stored,
        execution_id: &ExecutionId,
        native: &NativeIdentity,
        controller: &Controller,
    ) -> DestroyedCustody {
        let owner = &stored.record.owner;
        let container_id = owner.container_id.clone();
        // A previous attempt may already have proven the family absent and only failed to write the
        // settlement: the kill consumed the proof (the root is dead now), so finish the settlement alone.
        if controller.family_proven_absent() {
            return self.settle_destroyed_custody(stored, execution_id, &container_id).await;
        }
        // The supervisor must be affirmatively gone: an alive, unreadable or unproven helper keeps the
        // supervisor's own retirement the only authority.
        match self
            .pinned_identity(&container_id, native.helper_pid, native.helper_start_time)
            .await
        {
            PinnedIdentity::Gone => {}
            PinnedIdentity::Alive | PinnedIdentity::Unknown => return DestroyedCustody::Intact,
        }
        let (reported, capped) = controller.family_report();
        // Only an artifact that affirmed family reporting, with every report within the pinning bound, can
        // prove the absence of members that left the observable family.
        let provable = self
            .command_runtime
            .as_ref()
            .is_some_and(|runtime| runtime.reports_family())
            && !capped;
        let Some(exec_id) = self
            .seed_destroyed_family(execution_id, &owner.lease_id, native, &reported)
            .await
        else {
            return DestroyedCustody::Intact;
        };
        // The command must be affirmatively alive: its live subtree is part of the census.
        let rooted = self
            .pinned_identity(&container_id, native.root_pid, native.root_start_time)
            .await
            == PinnedIdentity::Alive;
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
            // The census converged: it signaled the family and no member survived. Only the reported family,
            // the live command's subtree and the marker family together prove the launch's family absent.
            SignalOutcome::Signaled if rooted && provable => {}
            // A survivor, an unconverged census, an unproven family, or a family that vanished before the
            // command could be censused: nothing is proven, and the custody stays unsettled.
            _ => return DestroyedCustody::Intact,
        }
        controller.mark_family_proven_absent();
        self.settle_destroyed_custody(stored, execution_id, &container_id).await
    }

    /// Writes the canceled settlement for a launch whose family was proven absent. A concurrent custody change
    /// or a transient write failure is retried from the current record, so a proven absence is never wedged
    /// behind one failed write.
    async fn settle_destroyed_custody(
        &self,
        stored: &Stored,
        execution_id: &ExecutionId,
        container_id: &str,
    ) -> DestroyedCustody {
        let owner = &stored.record.owner;
        for _ in 0..MAX_CUSTODY_ATTEMPTS {
            let Ok(Some(latest)) = self.command_custody.load(owner, &stored.record.launch_key).await else {
                // The record cannot be read back; retry the same attempt.
                continue;
            };
            if matches!(latest.record.phase, Phase::Canceled | Phase::Preserved) {
                // Settled already (a replay raced the settlement): only a destroyed settlement carries
                // this proof, and its completion is recorded the same way.
                if !latest.record.destroyed {
                    return DestroyedCustody::Intact;
                }
                self.record_destroyed_completion(execution_id, &owner.lease_id, container_id)
                    .await;
                return DestroyedCustody::Settled(Box::new(latest.record));
            }
            // A concurrent change or a transient write failure reloads and retries the settlement.
            if let Ok(Some(ended)) = self.command_custody.end_destroyed(&latest).await {
                self.record_destroyed_completion(execution_id, &owner.lease_id, container_id)
                    .await;
                return DestroyedCustody::Settled(Box::new(ended.record));
            }
        }
        DestroyedCustody::Intact
    }

    /// Pins the command's root identity and every member the supervisor reported holding into the execution's
    /// tracked family, so the census reaches exactly the processes the custody record named and a reused PID
    /// can never redirect the kill. Returns the engine exec that carries the command.
    async fn seed_destroyed_family(
        &self,
        execution_id: &ExecutionId,
        lease_id: &LeaseId,
        native: &NativeIdentity,
        reported: &[sandbox_command_supervisor::protocol::Identity],
    ) -> Option<String> {
        let mut executions = self.executions.lock().await;
        let state = executions.get_mut(execution_id)?;
        if state.lease_id() != lease_id {
            return None;
        }
        let exec_id = state.exec_id().map(str::to_owned)?;
        let mut family = state.family().to_vec();
        let mut pin = |pid: u32, start_time: u64| {
            let member = FamilyMember { pid, start_time };
            if !family.contains(&member) {
                family.push(member);
            }
        };
        pin(native.root_pid, native.root_start_time);
        for member in reported {
            pin(member.pid, member.start_time);
        }
        state.set_family(family);
        Some(exec_id)
    }

    /// Reads one pinned identity inside the container. The probe's own failure to run is unproven, never gone.
    async fn pinned_identity(&self, container_id: &str, pid: u32, start_time: u64) -> PinnedIdentity {
        let script = vec![
            "sh".to_owned(),
            "-c".to_owned(),
            PINNED_IDENTITY_SCRIPT.to_owned(),
            "sh".to_owned(),
            pid.to_string(),
            start_time.to_string(),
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
            Ok(output) => classify_pinned_identity(&output),
            Err(_) => PinnedIdentity::Unknown,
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

/// Maps one pinned-identity probe run to its conclusion. Only a clean exit with the probe's exact word on
/// stdout proves anything; every abnormal exit, stderr byte, truncation, timeout or foreign word is
/// [`PinnedIdentity::Unknown`], which keeps a retirement pending rather than authorizing it.
fn classify_pinned_identity(output: &CommandOutput) -> PinnedIdentity {
    if output.exit_code != 0
        || !output.stderr.is_empty()
        || output.truncated.is_truncated()
        || output.timed_out.is_timed_out()
    {
        return PinnedIdentity::Unknown;
    }
    match output.stdout.as_slice() {
        b"alive" | b"alive\n" => PinnedIdentity::Alive,
        b"gone" | b"gone\n" => PinnedIdentity::Gone,
        _ => PinnedIdentity::Unknown,
    }
}

#[cfg(test)]
mod tests;
