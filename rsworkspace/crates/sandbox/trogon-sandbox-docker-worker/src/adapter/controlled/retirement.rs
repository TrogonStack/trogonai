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
use crate::adapter::constants::MAX_TRACKED_FAMILY;

use crate::adapter::constants::{EXECUTION_ID_ENV, SIGNAL_EXEC_USER};
use crate::adapter::exec_outcome::{FamilyMember, SignalScan, classify_signal_scan};
use crate::adapter::streaming_context::StreamingContext;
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
        // Every probe and the family census run from the sealed, read-only supervisor artifact, never from
        // an interpreter in the guest's writable rootfs: a root guest can replace `sh`, so its output could
        // not prove anything about custody.
        let mount = self
            .active
            .lock()
            .await
            .get(owner.lease_id.as_str())
            .and_then(|held| held.runtime_mount.clone());
        let Some(mount) = mount else {
            eprintln!("takeover: no runtime mount");
            return DestroyedCustody::Intact;
        };
        // The supervisor must be affirmatively gone: an alive, unreadable or unproven helper keeps the
        // supervisor's own retirement the only authority.
        match self
            .pinned_identity(&container_id, &mount, native.helper_pid, native.helper_start_time)
            .await
        {
            PinnedIdentity::Gone => {}
            PinnedIdentity::Alive | PinnedIdentity::Unknown => {
                eprintln!("takeover: helper probe not gone");
                return DestroyedCustody::Intact;
            }
        }
        let (reported, capped) = controller.family_report();
        // Only an artifact that affirmed family reporting, with every report within the pinning bound, can
        // prove the absence of members that left the observable family.
        let provable = self
            .command_runtime
            .as_ref()
            .is_some_and(|runtime| runtime.reports_family())
            && !capped;
        if !self
            .seed_destroyed_family(execution_id, &owner.lease_id, native, &reported)
            .await
        {
            eprintln!("takeover: seed failed");
            return DestroyedCustody::Intact;
        }
        // The command must be affirmatively alive: its live subtree is part of the census. When it is not —
        // or the family is unprovable — the retirement below still runs, because retiring every member the
        // worker can observe is the caller's intent; only the settlement needs the full proof.
        let rooted = self
            .pinned_identity(&container_id, &mount, native.root_pid, native.root_start_time)
            .await
            == PinnedIdentity::Alive;
        eprintln!("takeover: rooted={rooted} provable={provable}");
        // The report can keep arriving while the census runs: a new adopted member or an overflow observed
        // during the scan makes this pass stale, so the pins are re-read and the census repeated.
        let mut unprovable = false;
        for _ in 0..3 {
            let tokens = {
                let executions = self.executions.lock().await;
                let Some(state) = executions.get(execution_id) else {
                    return DestroyedCustody::Intact;
                };
                if state.lease_id() != &owner.lease_id {
                    return DestroyedCustody::Intact;
                }
                state.family().to_vec()
            };
            match self
                .sealed_retirement_scan(&container_id, &mount, execution_id, native.root_start_time, &tokens)
                .await
            {
                // The sealed census converged over the pinned family with no survivor — whether this scan
                // signaled it or the guest already killed it. The kill consumes the proof (the root is dead
                // now), so record the checkpoint before any later step can fail: a retry after it settles
                // the reconciliation instead of failing the root-alive check forever. The checkpoint records
                // the consumed proof, not the snapshot: the gate below is reachable only after this
                // iteration's converged scan covered the whole report, because an unseen member re-pins and
                // re-scans before the loop can settle.
                SignalScan::Signaled { survivors } if survivors.is_empty() => {
                    if rooted && provable {
                        controller.mark_family_retired();
                    }
                }
                // The visible family was retired, but a process the launch could have created hides
                // its environment: absence cannot be proven, so the settlement stays pending — a
                // later attempt settles once the hidden process is gone.
                SignalScan::RetiredUnprovable => {
                    if rooted && provable {
                        controller.mark_family_retired();
                    }
                    unprovable = true;
                }
                _ => return DestroyedCustody::Intact,
            }
            // The collector may still be draining buffered family frames from the dead supervisor's
            // stream: take the final snapshot only once the stream has ended, so a member reported in
            // those last frames is never missed. An incomplete stream keeps the cancellation pending.
            if !self
                .wait_collector_finished(execution_id, &owner.lease_id, controller)
                .await
            {
                eprintln!("takeover: collector drain unproven");
                return DestroyedCustody::Intact;
            }
            let (latest, capped) = controller.family_report();
            if capped {
                return DestroyedCustody::Intact;
            }
            let pinned: Vec<FamilyMember> = tokens;
            let unseen = latest.iter().any(|member| {
                !pinned.contains(&FamilyMember {
                    pid: member.pid,
                    start_time: member.start_time,
                })
            });
            if unseen {
                // A member was reported after the scan began: pin it and scan again.
                let mut executions = self.executions.lock().await;
                let Some(state) = executions.get_mut(execution_id) else {
                    return DestroyedCustody::Intact;
                };
                let mut family = state.family().to_vec();
                for member in &latest {
                    let pin = FamilyMember {
                        pid: member.pid,
                        start_time: member.start_time,
                    };
                    if !family.contains(&pin) && family.len() < MAX_TRACKED_FAMILY {
                        family.push(pin);
                    }
                }
                state.set_family(family);
                continue;
            }
            // Settling needs the whole proof — the live root's anchored subtree and a provable family —
            // while the observable members above were retired either way. The checkpoint carries the proof
            // a converged census already consumed, so a retry after a drain timeout or a failed write still
            // settles once the collector's final report reconciles.
            if !controller.family_retired() || unprovable {
                return DestroyedCustody::Intact;
            }
            controller.mark_family_proven_absent();
            return self.settle_destroyed_custody(stored, execution_id, &container_id).await;
        }
        DestroyedCustody::Intact
    }

    /// Waits until the launch's collector has finished consuming the supervisor stream, and accepts the
    /// family report as final only when the collector recorded a clean, frame-aligned end of stream. A
    /// collector whose task ends on a stream error or inside a partial frame ends just the same, but its
    /// report may have missed frames, so absence stays unproven.
    async fn wait_collector_finished(
        &self,
        execution_id: &ExecutionId,
        lease_id: &LeaseId,
        controller: &Controller,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let draining = {
            let executions = self.executions.lock().await;
            let Some(state) = executions.get(execution_id) else {
                return false;
            };
            if state.lease_id() != lease_id {
                return false;
            }
            match state {
                // The collector already recorded its outcome: it has finished reading the stream.
                ExecutionState::Completed { .. } => None,
                ExecutionState::Running { task, .. } => Some(task.clone()),
            }
        };
        if let Some(Some(task)) = draining
            && tokio::time::timeout_at(deadline, task.join()).await.is_err()
        {
            return false;
        }
        controller.stream_ended_cleanly()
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
            let loaded = self.command_custody.load(owner, &stored.record.launch_key).await;
            let latest = match loaded {
                // The record cannot be read back; retry the same attempt.
                Err(_) => continue,
                Ok(record) => record,
            };
            let Some(latest) = latest else {
                // The custody record was removed (a lease cleanup raced the settlement): there is nothing
                // left to settle, and a missing record does not come back to be retried.
                return DestroyedCustody::Intact;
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
    /// can never redirect the kill.
    async fn seed_destroyed_family(
        &self,
        execution_id: &ExecutionId,
        lease_id: &LeaseId,
        native: &NativeIdentity,
        reported: &[sandbox_command_supervisor::protocol::Identity],
    ) -> bool {
        let mut executions = self.executions.lock().await;
        let Some(state) = executions.get_mut(execution_id) else {
            return false;
        };
        if state.lease_id() != lease_id {
            return false;
        }
        let mut family = state.family().to_vec();
        let mut pin = |pid: u32, start_time: u64, cap: usize| {
            let member = FamilyMember { pid, start_time };
            if !family.contains(&member) && family.len() < cap {
                family.push(member);
            }
        };
        // The root's slot is reserved first: MAX_TRACKED_FAMILY is the pinning bound plus exactly that
        // slot, so the root pin can never be dropped at the bound and a full report of the pinning bound
        // still fits alongside it.
        pin(native.root_pid, native.root_start_time, MAX_TRACKED_FAMILY);
        for member in reported {
            pin(member.pid, member.start_time, MAX_TRACKED_FAMILY);
        }
        state.set_family(family);
        true
    }

    /// Reads one pinned identity inside the container from the sealed artifact. The probe's own failure to run
    /// is unproven, never gone.
    async fn pinned_identity(
        &self,
        container_id: &str,
        mount: &RuntimeMount,
        pid: u32,
        start_time: u64,
    ) -> PinnedIdentity {
        let command = vec![
            mount.executable(),
            "--pinned-identity".to_owned(),
            pid.to_string(),
            start_time.to_string(),
        ];
        match Self::exec_collect(
            &self.docker,
            container_id,
            command,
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

    /// Retires the execution's exact family with the sealed artifact's census: the pinned tokens, every process
    /// carrying the execution marker, and every descendant of those, frozen and killed until none remains. The
    /// artifact comes from the sealed read-only mount, so the guest cannot replace the code that answers.
    async fn sealed_retirement_scan(
        &self,
        container_id: &str,
        mount: &RuntimeMount,
        execution_id: &ExecutionId,
        native_root_start: u64,
        tokens: &[FamilyMember],
    ) -> SignalScan {
        let mut command = vec![
            mount.executable(),
            "--retire-family".to_owned(),
            signal_number(UnixSignal::Kill).to_string(),
            format!("{EXECUTION_ID_ENV}={}", execution_id.as_str()),
            // The root command's start time: a process that predates it can never be a family
            // member, so the census can skip a hidden environment on such a pre-launch sidecar.
            native_root_start.to_string(),
        ];
        command.extend(tokens.iter().copied().map(FamilyMember::token));
        match Self::exec_collect(
            &self.docker,
            container_id,
            command,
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
            Ok(output) => classify_signal_scan(UnixSignal::Kill, output.exit_code, &output.stdout),
            Err(error) => SignalScan::Unconfirmed {
                message: format!("sealed retirement census could not run: {error}"),
                survivors: Vec::new(),
            },
        }
    }

    /// Records the completion of a launch the takeover retired: its family is absent, so the command answers as a
    /// hard-canceled execution, the same exit convention the supervisor's own absence receipt produces. A
    /// streamed launch also gets its terminal exit marker, which its abandoned collector never published.
    pub(super) async fn record_destroyed_completion(
        &self,
        execution_id: &ExecutionId,
        lease_id: &LeaseId,
        container_id: &str,
    ) {
        let streamed = {
            let launches = self.launches.lock().await;
            launches.get(execution_id).is_some_and(|launch| launch.stream_output)
        };
        let exit_code = 128 + 9;
        {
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
                    exit_code,
                    stdout: Vec::new(),
                    // The retired family's collector ended with its supervisor, so any output it had
                    // buffered is unavailable: say so, and mark the result incomplete, instead of
                    // presenting an authoritative-looking empty result for a launch that had retained
                    // output.
                    stderr: b"command canceled after its supervisor was destroyed; retained output is unavailable"
                        .to_vec(),
                    timed_out: CommandTimeoutStatus::WithinDeadline,
                    truncated: OutputTruncation::Truncated,
                },
            };
        }
        if streamed {
            let context = StreamingContext::new(self.js.clone(), lease_id, execution_id);
            Self::publish_exit_marker(&context, exit_code).await;
        }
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
