use super::command_custody::{Absence, NativeIdentity, Owner, Phase, Record, Stored};
use super::command_runtime::RuntimeMount;
use super::supervised_exec::{Controller, Launch, Ready, prepare};
use super::{DockerWorkerProvider, ExecStdin, ExecutionState, OutputRetention};
use anyhow::{Context, ensure};
use std::collections::BTreeMap;
use std::time::Duration;
use trogon_sandbox_contract::{
    CancelCommandLaunchRequest, CancelCommandLaunchResponse, CommandExecution, CommandLaunchOrigin, ExecutionId,
    KillCommandResponse, LaunchKey, LeaseError, ProcessName, ProviderDispatchPayload, RunCommandRequest,
    RunCommandResponse, RunCommandStartedResponse, StdinMode, UnixSignal,
};
use trogon_sandbox_protocol::{MAX_CUSTODY_ATTEMPTS, VerifiedVerbScope, failed_launch_retry, global_verifier};
use trogon_sandbox_providers::BoundedDocker;

mod retirement;
use retirement::DestroyedCustody;

#[derive(Clone)]
pub(super) struct ControlledExecution {
    pub owner: Owner,
    pub launch_key: LaunchKey,
    pub controller: Controller,
}

pub(super) enum NativeCommandSupport {
    Ready(RuntimeMount),
    IncompatibleIsolation,
}

/// What an owner-side probe concluded about a container's isolation for the sealed runtime, shared by strong
/// launches and the public `command_readiness` answer so both judge a lease by identical evidence.
pub(super) enum NativeProbeOutcome {
    Ready(RuntimeMount),
    IncompatibleIsolation,
    Unavailable(trogon_sandbox_contract::CommandReadinessUnavailableReason),
}

fn incompatible_capability(capability: &str) -> bool {
    let canonical = capability.trim().to_ascii_uppercase();
    matches!(
        canonical.strip_prefix("CAP_").unwrap_or(&canonical),
        "ALL" | "SYS_PTRACE" | "SYS_ADMIN"
    )
}

/// Whether a container's isolation supports a cancellable launch, judged from the capability state
/// the engine gave the supervisor's probe process.
///
/// The engine derives that state from the same container configuration that governs every process
/// it starts in the container, so the probe's masks witness that configuration for any user: the
/// bounding set is per-process and inherited unchanged by every fork, thread and exec below it, and
/// no exec or file capability can grant a process more than it. The inheritable set is separate
/// from the bounding set and can add capabilities again on an exec whose file inheritable mask
/// names them, so it is judged on its own. A non-root probe user empties the process's own
/// effective and permitted masks but changes neither ceiling, so the judgment does not weaken with
/// the user; the worker still probes as an explicit root user so the evidence never depends on the
/// launch's user at all. Every mask must stay inside the worker's retained set for the launch to
/// be cancellable.
fn strong_isolation_holds(capabilities: &sandbox_command_supervisor::ProcessCapabilities) -> bool {
    (capabilities.effective
        | capabilities.permitted
        | capabilities.inheritable
        | capabilities.bounding
        | capabilities.ambient)
        & !super::constants::STRONG_LAUNCH_CAPABILITIES
        == 0
}

/// What the supervisor's capability report says about a container's isolation for a strong launch.
enum StrongIsolation {
    /// Every capability mask stayed inside the worker's retained set.
    Holds,
    /// The container's processes can hold capabilities outside it.
    Incompatible,
}

/// Reads the supervisor's capability report. A report that is missing, malformed or carries unknown
/// fields is a custody error, never a launch: an unproven container cannot support a cancellable
/// launch.
fn strong_isolation_evidence(stdout: &[u8]) -> Result<StrongIsolation, LeaseError> {
    let capabilities: sandbox_command_supervisor::ProcessCapabilities =
        serde_json::from_slice(stdout.trim_ascii()).map_err(|_| custody_error())?;
    Ok(if strong_isolation_holds(&capabilities) {
        StrongIsolation::Holds
    } else {
        StrongIsolation::Incompatible
    })
}

fn incompatible_isolation() -> LeaseError {
    invalid(
        "command launch cancellation requires a container whose processes can hold no capability beyond the worker's retained set, and excludes privileged, ptrace or administration capabilities",
    )
}

struct PreparationGuard(Option<Controller>);
impl Drop for PreparationGuard {
    fn drop(&mut self) {
        if let Some(controller) = &self.0 {
            controller.close();
        }
    }
}

fn native_identity(ready: &Ready, digest: &str) -> Result<NativeIdentity, LeaseError> {
    Ok(NativeIdentity {
        helper_pid: ready.helper.pid,
        helper_start_time: ready.helper.start_time,
        root_pid: ready.root.pid,
        root_start_time: ready.root.start_time,
        process_group: ready.process_group.try_into().map_err(|_| custody_error())?,
        session: ready.session.try_into().map_err(|_| custody_error())?,
        artifact_digest: digest.into(),
        protocol: sandbox_command_supervisor::protocol::VERSION,
    })
}

fn signal_number(signal: UnixSignal) -> i32 {
    match signal {
        UnixSignal::Hup => 1,
        UnixSignal::Int => 2,
        UnixSignal::Quit => 3,
        UnixSignal::Kill => 9,
        UnixSignal::Usr1 => 10,
        UnixSignal::Usr2 => 12,
        UnixSignal::Term => 15,
    }
}

fn detached_process(request: &RunCommandRequest) -> Option<&trogon_sandbox_contract::ProcessSpec> {
    match &request.execution {
        CommandExecution::Detached { process, .. } => process.as_ref(),
        CommandExecution::Attached => None,
    }
}

fn started_deadline(request: &RunCommandRequest) -> trogon_sandbox_contract::CommandDeadline {
    match &request.execution {
        CommandExecution::Detached { deadline, .. } => *deadline,
        CommandExecution::Attached => trogon_sandbox_contract::CommandDeadline::default(),
    }
}

fn invalid(reason: &str) -> LeaseError {
    LeaseError::InvalidSpec { reason: reason.into() }
}
fn custody_error() -> LeaseError {
    LeaseError::Backend {
        message: "durable command custody could not establish exact ownership".into(),
    }
}

fn require_fresh_assigned_launch(owner: &Owner) -> Result<(), LeaseError> {
    if owner.target.is_some() {
        global_verifier()
            .fresh_command_launch_fence()
            .map_err(|error| LeaseError::Backend {
                message: error.to_string(),
            })?;
    }
    Ok(())
}

fn pending(message: &str) -> CancelCommandLaunchResponse {
    CancelCommandLaunchResponse::Pending {
        message: message.into(),
    }
}
fn settled(record: &Record) -> CancelCommandLaunchResponse {
    if record.phase == Phase::Preserved {
        match record.execution_id.clone() {
            Some(execution_id) => CancelCommandLaunchResponse::Preserved { execution_id },
            None => pending("preserved command has no execution identity"),
        }
    } else {
        // A launch whose supervisor was destroyed dropped its native binding, but it did start: its canceled
        // reply, and every replay of it, keeps the exact execution identity the record still holds.
        let execution_id = if record.destroyed {
            record.execution_id.clone()
        } else {
            record.native.as_ref().and(record.execution_id.clone())
        };
        CancelCommandLaunchResponse::Canceled { execution_id }
    }
}

impl DockerWorkerProvider {
    pub async fn bind_command_assignment(&self, payload: &ProviderDispatchPayload) -> anyhow::Result<()> {
        let _gate = self.authority_gate(&payload.lease_id).lock_owned().await;
        let mut active = self.active.lock().await;
        let held = active
            .get_mut(payload.lease_id.as_str())
            .context("no held Docker registration")?;
        ensure!(
            *held.request == payload.request,
            "dispatch changed the admitted lease request"
        );
        if let Some(target) = &payload.target {
            ensure!(
                target.worker_id.as_str() == self.worker_id,
                "dispatch targets a different actual worker"
            );
        }
        if held.dispatch_target_bound {
            ensure!(
                held.dispatch_target == payload.target,
                "dispatch changed its held assignment"
            );
        } else {
            held.dispatch_target = payload.target.clone();
            held.dispatch_target_bound = true;
        }
        Ok(())
    }

    async fn command_owner(
        &self,
        lease: &trogon_sandbox_contract::LeaseId,
        scope: &VerifiedVerbScope,
        subject: &str,
        payload: &[u8],
    ) -> Result<Owner, LeaseError> {
        if !scope.matches(subject, payload) || scope.scope().lease_id != *lease {
            return Err(invalid("command scope does not match the exact payload and lease"));
        }
        let active = self.active.lock().await;
        let held = active.get(lease.as_str()).ok_or_else(custody_error)?;
        if !held.dispatch_target_bound {
            return Err(invalid(
                "command registration has not completed independent dispatch admission",
            ));
        }
        let signed = scope.scope();
        if signed.tenant != held.request.tenant
            || signed
                .worker_id
                .as_ref()
                .is_some_and(|worker| worker.as_str() != self.worker_id)
        {
            return Err(invalid(
                "command scope differs from the admitted tenant or actual worker",
            ));
        }
        match &held.dispatch_target {
            Some(target)
                if signed.worker_id.as_ref().map(|worker| worker.as_str()) == Some(target.worker_id.as_str())
                    && signed.attempt_id.as_ref().map(|attempt| attempt.as_str())
                        == Some(target.attempt_id.as_str())
                    && signed.epoch == target.epoch => {}
            None if signed.attempt_id.is_none() && signed.epoch.is_none() => {}
            _ => {
                return Err(invalid(
                    "command scope differs from the independently admitted assignment",
                ));
            }
        }
        Ok(Owner {
            tenant: held.request.tenant.clone(),
            lease_id: lease.clone(),
            container_id: held.container_id.clone(),
            worker_id: self.worker_id.clone(),
            registration_id: held.registration_id.clone(),
            target: held.dispatch_target.clone(),
        })
    }

    async fn owner_is_held(&self, owner: &Owner) -> bool {
        self.active
            .lock()
            .await
            .get(owner.lease_id.as_str())
            .is_some_and(|held| {
                held.dispatch_target_bound
                    && held.request.tenant == owner.tenant
                    && held.container_id == owner.container_id
                    && held.registration_id == owner.registration_id
                    && held.dispatch_target == owner.target
                    && self.worker_id == owner.worker_id
            })
    }

    pub fn supervises_closed_command(&self, request: &RunCommandRequest) -> bool {
        self.command_runtime.is_some()
            && matches!(
                request.execution,
                CommandExecution::Detached {
                    stdin: StdinMode::Closed,
                    ..
                }
            )
    }

    async fn strong_prerequisites(
        &self,
        owner: &Owner,
        request: &RunCommandRequest,
    ) -> Result<NativeCommandSupport, LeaseError> {
        if self.command_runtime.is_none() {
            return Err(invalid(
                "command launch cancellation requires a configured immutable native supervisor",
            ));
        }
        let mount = self
            .active
            .lock()
            .await
            .get(owner.lease_id.as_str())
            .and_then(|held| held.runtime_mount.clone())
            .ok_or_else(custody_error)?;
        match self
            .probe_native_isolation(&owner.container_id, &mount, request.run_as_user.as_ref())
            .await
        {
            NativeProbeOutcome::Ready(mount) => Ok(NativeCommandSupport::Ready(mount)),
            NativeProbeOutcome::IncompatibleIsolation => Ok(NativeCommandSupport::IncompatibleIsolation),
            // Evidence that is missing, unreadable or wider than expected is a custody error, never a
            // launch: an unproven container cannot support a cancellable launch.
            NativeProbeOutcome::Unavailable(_) => Err(custody_error()),
        }
    }

    /// Judges whether `container_id`'s isolation supports the sealed runtime mounted at `mount`, from the
    /// capability evidence the engine itself reports plus the supervisor's own probes from inside the
    /// container. Strong launches and the public `command_readiness` answer both go through it, so a
    /// lease is judged by the same evidence either way.
    pub(super) async fn probe_native_isolation(
        &self,
        container_id: &str,
        mount: &RuntimeMount,
        user: Option<&trogon_sandbox_contract::SandboxUserName>,
    ) -> NativeProbeOutcome {
        let Some(runtime) = &self.command_runtime else {
            return NativeProbeOutcome::Unavailable(
                trogon_sandbox_contract::CommandReadinessUnavailableReason::RuntimeUnavailable,
            );
        };
        let unavailable = |reason| NativeProbeOutcome::Unavailable(reason);
        let probe = async {
            if runtime.verify_mount(&self.docker, container_id, mount).await.is_err() {
                return unavailable(trogon_sandbox_contract::CommandReadinessUnavailableReason::CustodyUnavailable);
            }
            let inspected = match self.docker.bounded_inspect_container(container_id, None).await {
                Ok(inspected) if inspected.id.as_deref() == Some(container_id) => inspected,
                _ => {
                    return unavailable(trogon_sandbox_contract::CommandReadinessUnavailableReason::CustodyUnavailable);
                }
            };
            let Some(host) = inspected.host_config.as_ref() else {
                return unavailable(trogon_sandbox_contract::CommandReadinessUnavailableReason::CustodyUnavailable);
            };
            // Privileged containers and explicitly added privileged capabilities are refused from the
            // engine's own report. A drop of every capability is not: Podman reports `CapDrop: ALL` as
            // the list of capabilities it expanded the drop to, so the launch is judged below by what
            // the container's processes can actually hold.
            if host.privileged == Some(true)
                || host.cap_add.as_ref().is_some_and(|capabilities| {
                    capabilities
                        .iter()
                        .any(|capability| incompatible_capability(capability))
                })
            {
                return NativeProbeOutcome::IncompatibleIsolation;
            }
            let output = match Self::exec_collect_capped(
                &self.docker,
                container_id,
                vec![mount.executable(), "--probe".into()],
                None,
                &BTreeMap::new(),
                ExecStdin::None,
                user.map(|user| user.as_str()),
                None,
                None,
                OutputRetention::Buffer,
                Some(1024),
                None,
                &trogon_sandbox_protocol::RedactionSet::default(),
            )
            .await
            {
                Ok(output) if output.exit_code == 0 && output.stderr.is_empty() && output.truncated.is_complete() => {
                    output
                }
                _ => return unavailable(trogon_sandbox_contract::CommandReadinessUnavailableReason::ProbeFailed),
            };
            let probed = sandbox_command_supervisor::protocol::decode_event(output.stdout.trim_ascii())
                .map(sandbox_command_supervisor::protocol::Event::into_wire);
            match probed {
                Ok(sandbox_command_supervisor::protocol::EventWire::Probe {
                    version,
                    supported: sandbox_command_supervisor::protocol::PlatformSupport::Supported,
                    reports_family,
                }) if version == sandbox_command_supervisor::protocol::VERSION => {
                    runtime.note_family_reporting(reports_family);
                }
                _ => return unavailable(trogon_sandbox_contract::CommandReadinessUnavailableReason::ProbeFailed),
            }
            // The supervisor reports the container's capability state from inside it, the same way on
            // every engine. Evidence that is missing or wider than expected is a custody error, never
            // a launch: an unproven container cannot support a cancellable launch. The report is read
            // as an explicit root user so the evidence does not depend on the launch's user.
            let output = match Self::exec_collect_capped(
                &self.docker,
                container_id,
                vec![mount.executable(), "--capabilities".into()],
                None,
                &BTreeMap::new(),
                ExecStdin::None,
                Some(super::constants::CAPABILITY_PROBE_USER),
                None,
                None,
                OutputRetention::Buffer,
                Some(256),
                None,
                &trogon_sandbox_protocol::RedactionSet::default(),
            )
            .await
            {
                Ok(output) if output.exit_code == 0 && output.stderr.is_empty() && output.truncated.is_complete() => {
                    output
                }
                _ => {
                    return unavailable(trogon_sandbox_contract::CommandReadinessUnavailableReason::CustodyUnavailable);
                }
            };
            match strong_isolation_evidence(output.stdout.trim_ascii()) {
                Ok(StrongIsolation::Holds) => NativeProbeOutcome::Ready(mount.clone()),
                Ok(StrongIsolation::Incompatible) => NativeProbeOutcome::IncompatibleIsolation,
                Err(_) => unavailable(trogon_sandbox_contract::CommandReadinessUnavailableReason::CustodyUnavailable),
            }
        };
        match tokio::time::timeout(Duration::from_secs(15), probe).await {
            Ok(outcome) => outcome,
            Err(_) => {
                NativeProbeOutcome::Unavailable(trogon_sandbox_contract::CommandReadinessUnavailableReason::ProbeFailed)
            }
        }
    }

    pub async fn run_controlled_command(
        &self,
        request: &RunCommandRequest,
        scope: &VerifiedVerbScope,
        subject: &str,
        payload: &[u8],
    ) -> RunCommandResponse {
        let result = async {
            let parsed: RunCommandRequest =
                serde_json::from_slice(payload).map_err(|_| invalid("invalid command payload"))?;
            if parsed != *request {
                return Err(invalid("command payload changed after verification"));
            }
            let owner = self.command_owner(&request.lease_id, scope, subject, payload).await?;
            if request.command.is_empty() {
                return Err(invalid("strong command has an empty argv"));
            }
            let key = if request.require_launch_cancellation.is_required() {
                request
                    .launch_key
                    .clone()
                    .ok_or_else(|| invalid("strong cancellation requires a launch key"))?
            } else {
                LaunchKey::new(format!("command-{}", crate::fresh_id::fresh_id()))
                    .map_err(|_| invalid("generated launch key is invalid"))?
            };
            let CommandExecution::Detached {
                stdin: StdinMode::Closed,
                deadline,
                process,
            } = &request.execution
            else {
                return Err(invalid(
                    "strong cancellation requires detached execution with closed stdin",
                ));
            };
            let _gate = self.authority_gate(&request.lease_id).lock_owned().await;
            if !self.owner_is_held(&owner).await {
                return Err(custody_error());
            }
            match self.strong_prerequisites(&owner, request).await? {
                NativeCommandSupport::Ready(mount) => self.start_controlled(request, owner, &key, mount).await,
                NativeCommandSupport::IncompatibleIsolation if !request.require_launch_cancellation.is_required() => {
                    self.start_detached(
                        &request.lease_id,
                        request.command.clone(),
                        request.cwd.clone(),
                        request.env.as_map(),
                        request.timeout_seconds,
                        request.run_as_user.as_ref(),
                        request.stream_output.is_enabled(),
                        StdinMode::Closed,
                        request.output_retention,
                        *deadline,
                        trogon_sandbox_protocol::effective_max_output_bytes(request.max_output_bytes, usize::MAX),
                        process.clone(),
                        trogon_sandbox_protocol::RedactionSet::from_request_values(&request.redact_values),
                        None,
                        None,
                    )
                    .await
                    .map_err(|_| custody_error())
                }
                NativeCommandSupport::IncompatibleIsolation => Err(incompatible_isolation()),
            }
        }
        .await;
        match result {
            Ok(started) => RunCommandResponse::Started(started),
            Err(error) => RunCommandResponse::Denied(error),
        }
    }

    async fn start_controlled(
        &self,
        request: &RunCommandRequest,
        owner: Owner,
        key: &LaunchKey,
        mount: RuntimeMount,
    ) -> Result<RunCommandStartedResponse, LeaseError> {
        let fingerprint = super::launch_fingerprint::launch_fingerprint(request).map_err(|_| custody_error())?;
        let mut reserved = None;
        for _ in 0..MAX_CUSTODY_ATTEMPTS {
            if let Some(stored) = self
                .command_custody
                .load(&owner, key)
                .await
                .map_err(|_| custody_error())?
            {
                if stored.record.phase == Phase::Canceled || stored.record.cancel_requested {
                    return Err(invalid("the command launch was canceled"));
                }
                if stored.record.fingerprint.as_deref() != Some(fingerprint.as_str()) {
                    return Err(invalid("launch key was retained for another command"));
                }
                if stored.record.phase == Phase::Failed {
                    return Err(failed_launch_retry());
                }
                if matches!(stored.record.phase, Phase::Running | Phase::Preserved) {
                    let execution_id = stored.record.execution_id.ok_or_else(custody_error)?;
                    if !self.executions.lock().await.contains_key(&execution_id) {
                        return Err(custody_error());
                    }
                    if stored.record.phase == Phase::Running {
                        let controls = self.controlled_executions.lock().await;
                        let control = controls.get(&execution_id).ok_or_else(custody_error)?;
                        if control.owner != owner || control.launch_key != *key || !control.controller.released() {
                            return Err(custody_error());
                        }
                    }
                    return Ok(RunCommandStartedResponse {
                        execution_id,
                        origin: stored.record.origin.ok_or_else(custody_error)?,
                    });
                }
                return Err(custody_error());
            }
            require_fresh_assigned_launch(&owner)?;
            let reused = if let Some(name) =
                detached_process(request).and_then(|process| process.name.as_ref().map(ProcessName::as_str))
            {
                let processes = self.processes.lock().await;
                let executions = self.executions.lock().await;
                processes
                    .iter()
                    .find(|(id, meta)| {
                        meta.lease_id == request.lease_id
                            && meta.name.as_ref().map(ProcessName::as_str) == Some(name)
                            && executions.get(*id).is_some_and(|state| state.exit_code().is_none())
                    })
                    .map(|(id, _)| id.clone())
            } else {
                None
            };
            let execution_id = reused
                .clone()
                .unwrap_or_else(|| ExecutionId::new(crate::fresh_id::fresh_id()));
            if let Some(stored) = self
                .command_custody
                .create(Record::reserved(
                    owner.clone(),
                    key,
                    fingerprint.clone(),
                    execution_id.clone(),
                    reused.is_some(),
                ))
                .await
                .map_err(|_| custody_error())?
            {
                if reused.is_some() {
                    return Ok(RunCommandStartedResponse {
                        execution_id,
                        origin: CommandLaunchOrigin::Reused,
                    });
                }
                reserved = Some(stored);
                break;
            }
        }
        let reserved = reserved.ok_or_else(custody_error)?;
        let execution_id = reserved.record.execution_id.clone().ok_or_else(custody_error)?;
        let (controller, launch) = prepare(&execution_id, request.clone()).map_err(|_| custody_error())?;
        let mut guard = PreparationGuard(Some(controller.clone()));
        match self
            .launch_reserved(request, &mount, &reserved, &controller, launch)
            .await
        {
            Ok(started) => {
                guard.0 = None;
                Ok(started)
            }
            Err(error) => Err(self
                .end_failed_launch(reserved, &execution_id, &controller, error)
                .await),
        }
    }

    /// Starts the supervisor of a reserved launch, binds it, and releases its command last. Its caller ends the launch
    /// when any step fails.
    async fn launch_reserved(
        &self,
        request: &RunCommandRequest,
        mount: &RuntimeMount,
        reserved: &Stored,
        controller: &Controller,
        launch: Launch,
    ) -> Result<RunCommandStartedResponse, LeaseError> {
        let owner = &reserved.record.owner;
        let key = &reserved.record.launch_key;
        let execution_id = reserved.record.execution_id.clone().ok_or_else(custody_error)?;
        let mut preparing = reserved.record.clone();
        preparing.phase = Phase::Preparing;
        self.command_custody
            .replace(reserved, preparing)
            .await
            .map_err(|_| custody_error())?
            .ok_or_else(custody_error)?;
        require_fresh_assigned_launch(owner)?;
        let started = self
            .start_detached(
                &request.lease_id,
                vec![
                    mount.executable(),
                    "--execution-id".into(),
                    execution_id.as_str().to_owned(),
                ],
                request.cwd.clone(),
                request.env.as_map(),
                request.timeout_seconds,
                request.run_as_user.as_ref(),
                request.stream_output.is_enabled(),
                StdinMode::Closed,
                request.output_retention,
                started_deadline(request),
                trogon_sandbox_protocol::effective_max_output_bytes(request.max_output_bytes, usize::MAX),
                detached_process(request).cloned(),
                trogon_sandbox_protocol::RedactionSet::from_request_values(&request.redact_values),
                Some(execution_id.clone()),
                Some(launch),
            )
            .await
            .map_err(|_| custody_error())?;
        if started.execution_id != execution_id || started.origin != CommandLaunchOrigin::Created {
            return Err(custody_error());
        }
        if let Some(launch) = self.launches.lock().await.get_mut(&execution_id) {
            launch.command = request.command.clone();
            launch.controlled_request = Some(Box::new(request.clone()));
        } else {
            return Err(custody_error());
        }
        let ready = controller.ready().await.map_err(|_| custody_error())?;
        let native = native_identity(&ready, &mount.digest)?;
        let mut bound = None;
        for _ in 0..MAX_CUSTODY_ATTEMPTS {
            let current = self
                .command_custody
                .load(owner, key)
                .await
                .map_err(|_| custody_error())?
                .ok_or_else(custody_error)?;
            if current.record.phase != Phase::Preparing {
                return Err(custody_error());
            }
            let mut next = current.record.clone();
            next.native = Some(native.clone());
            next.phase = Phase::Bound;
            if let Some(stored) = self
                .command_custody
                .replace(&current, next)
                .await
                .map_err(|_| custody_error())?
            {
                bound = Some(stored);
                break;
            }
        }
        let bound = bound.ok_or_else(custody_error)?;
        self.controlled_executions.lock().await.insert(
            execution_id.clone(),
            ControlledExecution {
                owner: owner.clone(),
                launch_key: key.clone(),
                controller: controller.clone(),
            },
        );
        if bound.record.cancel_requested {
            return Err(invalid("the command launch was canceled"));
        }
        let mut running = bound.record.clone();
        running.phase = Phase::Running;
        if self
            .command_custody
            .replace(&bound, running)
            .await
            .map_err(|_| custody_error())?
            .is_none()
        {
            return Err(custody_error());
        }
        require_fresh_assigned_launch(owner)?;
        controller.release().await.map_err(|_| custody_error())?;
        Ok(started)
    }

    pub async fn cancel_controlled_command(
        &self,
        request: &CancelCommandLaunchRequest,
        scope: &VerifiedVerbScope,
        subject: &str,
        payload: &[u8],
    ) -> CancelCommandLaunchResponse {
        if !serde_json::from_slice::<CancelCommandLaunchRequest>(payload).is_ok_and(|parsed| parsed == *request) {
            return CancelCommandLaunchResponse::Denied(invalid("command cancellation payload changed"));
        }
        let owner = match self.command_owner(&request.lease_id, scope, subject, payload).await {
            Ok(owner) => owner,
            Err(error) => return CancelCommandLaunchResponse::Denied(error),
        };
        self.cancel_by_owner(owner, &request.launch_key).await
    }

    async fn cancel_by_owner(&self, owner: Owner, key: &LaunchKey) -> CancelCommandLaunchResponse {
        for _ in 0..MAX_CUSTODY_ATTEMPTS {
            let stored = match self.command_custody.load(&owner, key).await {
                Ok(Some(stored)) => stored,
                Ok(None) => match self
                    .command_custody
                    .create(Record::canceled_before_start(owner.clone(), key))
                    .await
                {
                    Ok(Some(stored)) => {
                        let _gate = self.authority_gate(&owner.lease_id).lock_owned().await;
                        if !self.owner_is_held(&owner).await {
                            return pending("command registration changed before cancellation settled");
                        }
                        return settled(&stored.record);
                    }
                    Ok(None) => continue,
                    Err(_) => return pending("durable cancellation intent is unavailable"),
                },
                Err(_) => return pending("command custody or its exact owner is unavailable"),
            };
            if matches!(stored.record.phase, Phase::Canceled | Phase::Preserved) {
                let _gate = self.authority_gate(&owner.lease_id).lock_owned().await;
                if !self.owner_is_held(&owner).await {
                    return pending("command registration changed before cancellation replay");
                }
                return self.settled_with_destroyed_marker(&stored.record).await;
            }
            let stored = if stored.record.cancel_requested {
                stored
            } else {
                let mut next = stored.record.clone();
                next.cancel_requested = true;
                if matches!(next.phase, Phase::Reserved | Phase::Failed) {
                    next.phase = Phase::Canceled;
                }
                match self.command_custody.replace(&stored, next).await {
                    Ok(Some(stored)) => stored,
                    Ok(None) => continue,
                    Err(_) => return pending("durable cancellation intent is unavailable"),
                }
            };
            if stored.record.phase == Phase::Canceled {
                let _gate = self.authority_gate(&owner.lease_id).lock_owned().await;
                if !self.owner_is_held(&owner).await {
                    return pending("command registration changed before cancellation settled");
                }
                return self.settled_with_destroyed_marker(&stored.record).await;
            }
            if stored.record.native.is_none() {
                return pending("original bootstrap has not established exact native custody");
            }
            let _gate = self.authority_gate(&owner.lease_id).lock_owned().await;
            // A launch holds the gate until it is settled, so its record may have ended while this waited.
            return match self.command_custody.load(&owner, key).await {
                Ok(Some(stored)) => self.cancel_controlled_record(stored).await,
                _ => pending("command custody became unavailable"),
            };
        }
        pending("command custody changed concurrently")
    }

    /// Answers a settled record, first retrying the streamed exit marker a destroyed settlement may have
    /// failed to publish: a replay is the last chance to give the broker's log store its termination
    /// signal, and every settled-return path must take it — not only the one that re-enters the
    /// controlled flow.
    async fn settled_with_destroyed_marker(&self, record: &Record) -> CancelCommandLaunchResponse {
        if record.destroyed {
            let owner = &record.owner;
            if let Some(execution_id) = &record.execution_id {
                self.record_destroyed_completion(execution_id, &owner.lease_id, &owner.container_id)
                    .await;
            }
        }
        settled(record)
    }

    async fn cancel_controlled_record(&self, mut stored: Stored) -> CancelCommandLaunchResponse {
        for _ in 0..MAX_CUSTODY_ATTEMPTS {
            if !self.owner_is_held(&stored.record.owner).await {
                return pending("command registration or native container changed");
            }
            if matches!(stored.record.phase, Phase::Canceled | Phase::Preserved) {
                // A destroyed settlement's streamed exit marker may have failed to publish when the
                // settlement was written: the replay retries it before answering, so a durable
                // cancellation never stands without its log termination signal.
                return self.settled_with_destroyed_marker(&stored.record).await;
            }
            if !stored.record.cancel_requested {
                return pending("durable cancellation intent is not established");
            }
            let Some(native) = &stored.record.native else {
                return pending("native bootstrap ownership remains pending");
            };
            let Some(execution_id) = &stored.record.execution_id else {
                return pending("native execution identity is unavailable");
            };
            let controlled = match self.controlled_executions.lock().await.get(execution_id).cloned() {
                Some(controlled)
                    if controlled.owner == stored.record.owner && controlled.launch_key == stored.record.launch_key =>
                {
                    controlled
                }
                _ => return pending("exact local supervisor control is unavailable"),
            };
            let ready = match controlled.controller.ready().await {
                Ok(ready) => ready,
                Err(_) => return pending("native supervisor identity is unavailable"),
            };
            if native_identity(&ready, &native.artifact_digest).as_ref().ok() != Some(native) {
                return pending("native supervisor binding changed");
            }
            if controlled.controller.signal(9).await.is_err() {
                return match self
                    .retire_destroyed_custody(&stored, execution_id, native, &controlled.controller)
                    .await
                {
                    DestroyedCustody::Settled(record) => settled(&record),
                    DestroyedCustody::Intact => pending("native hard cancellation acknowledgement is unconfirmed"),
                };
            }
            let absence = match controlled.controller.absent().await {
                Ok(absence) => absence,
                Err(_) => {
                    return match self
                        .retire_destroyed_custody(&stored, execution_id, native, &controlled.controller)
                        .await
                    {
                        DestroyedCustody::Settled(record) => settled(&record),
                        DestroyedCustody::Intact => pending("complete native family absence remains unconfirmed"),
                    };
                }
            };
            if !self.wait_completed(execution_id, Duration::from_secs(5)).await {
                return pending("native output completion remains unconfirmed");
            }
            if !matches!(self.executions.lock().await.get(execution_id),
                Some(ExecutionState::Completed { lease_id, .. }) if *lease_id == stored.record.owner.lease_id)
            {
                return pending("exact native output completion is unavailable");
            }
            let mut next = stored.record.clone();
            next.phase = Phase::Canceled;
            next.absence = Some(Absence {
                released: absence.released,
                root_exit_code: absence.root_exit_code,
                root_signal: absence.root_signal,
                timed_out: absence.timed_out,
                canceled: absence.canceled,
                reaped_count: absence.reaped_count,
            });
            match self.command_custody.replace(&stored, next).await {
                Ok(Some(stored)) => return settled(&stored.record),
                Ok(None) => {}
                Err(_) => return pending("native cleanup could not be durably settled"),
            }
            stored = match self
                .command_custody
                .load(&stored.record.owner, &stored.record.launch_key)
                .await
            {
                Ok(Some(stored)) => stored,
                _ => return pending("command custody became unavailable"),
            };
        }
        pending("command custody changed concurrently")
    }

    pub(super) async fn kill_controlled(
        &self,
        controlled: &ControlledExecution,
        signal: UnixSignal,
    ) -> KillCommandResponse {
        let owner = &controlled.owner;
        if !self.owner_is_held(owner).await {
            return KillCommandResponse::Denied(custody_error());
        }
        let stored = match self.command_custody.load(owner, &controlled.launch_key).await {
            Ok(Some(stored)) => stored,
            _ => return KillCommandResponse::Denied(custody_error()),
        };
        let Some(execution_id) = stored.record.execution_id.as_ref() else {
            return KillCommandResponse::NotFound;
        };
        if matches!(self.executions.lock().await.get(execution_id), Some(ExecutionState::Completed { lease_id, .. }) if *lease_id == owner.lease_id)
        {
            return KillCommandResponse::AlreadyCompleted;
        }
        if signal != UnixSignal::Kill {
            let _gate = self.authority_gate(&owner.lease_id).lock_owned().await;
            if !self.owner_is_held(owner).await {
                return KillCommandResponse::Denied(custody_error());
            }
            let ready = match controlled.controller.ready().await {
                Ok(ready) => ready,
                Err(_) => return KillCommandResponse::Denied(custody_error()),
            };
            let Some(native) = &stored.record.native else {
                return KillCommandResponse::Denied(custody_error());
            };
            if native_identity(&ready, &native.artifact_digest).as_ref().ok() != Some(native) {
                return KillCommandResponse::Denied(custody_error());
            }
            return match controlled.controller.signal(signal_number(signal)).await {
                Ok(true) => KillCommandResponse::Signaled,
                Ok(false) if controlled.controller.completion().is_some() => KillCommandResponse::AlreadyCompleted,
                _ => KillCommandResponse::Denied(custody_error()),
            };
        }
        match self.cancel_by_owner(owner.clone(), &controlled.launch_key).await {
            CancelCommandLaunchResponse::Canceled { .. } => KillCommandResponse::Signaled,
            _ => KillCommandResponse::Denied(custody_error()),
        }
    }

    pub(super) async fn restart_controlled(
        &self,
        lease_id: &trogon_sandbox_contract::LeaseId,
        previous_id: &ExecutionId,
        mut request: RunCommandRequest,
    ) -> Result<RunCommandStartedResponse, LeaseError> {
        let controlled = self
            .controlled_executions
            .lock()
            .await
            .get(previous_id)
            .cloned()
            .ok_or_else(custody_error)?;
        let owner = controlled.owner;
        let _gate = self.authority_gate(lease_id).lock_owned().await;
        if owner.lease_id != *lease_id || !self.owner_is_held(&owner).await {
            return Err(custody_error());
        }
        let mount = match self.strong_prerequisites(&owner, &request).await? {
            NativeCommandSupport::Ready(mount) => mount,
            NativeCommandSupport::IncompatibleIsolation => return Err(incompatible_isolation()),
        };
        let key = LaunchKey::new(format!("restart-{}", crate::fresh_id::fresh_id()))
            .map_err(|_| invalid("generated launch key is invalid"))?;
        request.launch_key = Some(key.clone());
        self.start_controlled(&request, owner, &key, mount).await
    }
}

#[cfg(test)]
mod tests;
