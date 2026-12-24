//! TTY execution for the managed `shell` tool.

use std::future::{Future, poll_fn};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_contracts::CommandEnvironment;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Timer, Tracer, trace_log};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::shell_invocation::{self, InvocationError, ShellSpec as PermissionShellSpec};
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_terminal::action_executor;
use trogonai_harness_terminal::attention::ActorRole;
use trogonai_harness_terminal::authority::{
    AllowedControls, AuthorityClaim, Principal, TerminalLifetime, TransportRole,
};
use trogonai_harness_terminal::input::{ClosePolicy, Signal, WritePayload};
use trogonai_harness_terminal::lifecycle::Lifecycle;
use trogonai_harness_terminal::managed_observer::{self, Observer, ScreenRead};
use trogonai_harness_terminal::operation::{
    AuthorityPreparation, ProofSource, UnmintableAuthority, mint_start_persistence,
};
use trogonai_harness_terminal::request::{
    ActionRequest, CloseRequest, SessionTimeout, SignalRequest, StartRequest, StartTarget, StartWait, WaitRequest,
    WriteIntent, WriteRequest,
};
use trogonai_harness_terminal::result::{
    ActionOutcome, ActionResult, StructuredError, StructuredErrorCode, WaitResult,
};
use trogonai_harness_terminal::shell::{Backend, ReturnCondition, ShellSpec};
use trogonai_harness_terminal::store::profile_store::OwnerAuthorityReload;
use trogonai_harness_terminal::text::{AbsolutePath, AuthorityText, CommandText, NotBoundedText, ShellPath};
use trogonai_harness_tooling::command_admission::{CommandContext, CommandExecutionAuthority, CommandExecutionMode};
use trogonai_harness_tooling::managed_execution::{PreparedSnapshot, SnapshotState, TtyCursor, TtyUpdate};
use trogonai_harness_tooling::shell_snapshot::StartupApproval;
use trogonai_harness_types::SessionId;

use super::call_types::{ShellCallError, ShellCallResult, ShellExecutionContext};
use super::delivery::{FinishAction, finish_prepared, finish_prepared_with_accepted};
use super::errors::runtime_failure;
use super::input::Input;
use super::resolution::resolve_cwd;
use super::snapshot::status_from_outcome;

mod constants;
mod drain;
use constants::{AUTHORITY_UNAVAILABLE, CONTROL_SETTLEMENT_BUDGET, INVALID_REQUEST, TIMEOUT_EXPIRED, TRACE_SCOPE};
use drain::SlicedWait;

/// Everything one TTY shell call needs besides the shared execution context.
pub struct ShellTerminalWiring<'a, 'client> {
    /// The client the terminal host answers on.
    pub terminal_client: &'a mut trogonai_harness_terminal::client::Runtime<'client>,
    /// The private state the session's terminal authority is filed in.
    pub owner: &'a mut SessionChildCapability,
    /// The session that opened the terminals.
    pub durable_session_id: SessionId,
    /// The profile the session is running under.
    pub profile_user: AuthorityText,
    /// The workspace the session is working in.
    pub workspace_root: AbsolutePath,
    /// How the person is talking to trogonai.
    pub transport_role: TransportRole,
    /// Where the proof of a newly minted owner-catalog claim comes from.
    pub entropy: &'a dyn Entropy,
    /// What the store reads the time from.
    pub clock: &'a dyn Clock,
    /// What the store waits on.
    pub timer: &'a dyn Timer,
    /// Whether the work has been called off.
    pub cancel: &'a CancelToken,
    /// Where a refresh that had to be skipped is recorded.
    pub tracer: &'a Tracer,
}

struct EntropyProofSource<'a>(&'a dyn Entropy);

impl ProofSource for EntropyProofSource<'_> {
    fn proof_bytes(&mut self) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        self.0.fill(&mut bytes);
        bytes
    }
}

/// Releases an agent write lease on a TTY session.
///
/// # Errors
///
/// When the terminal host refuses cleanup for a reason other than a missing
/// session or lease conflict.
pub async fn release_agent_write_lease(
    wiring: &mut ShellTerminalWiring<'_, '_>,
    session_id: &str,
) -> Result<(), ReleaseAgentWriteLeaseError> {
    let session = SessionId::new(session_id).map_err(|_| ReleaseAgentWriteLeaseError::Invalid)?;
    let outcome = execute_settled_authorized_terminal(wiring, &session, write_release_request(&session))
        .await
        .map_err(|_| ReleaseAgentWriteLeaseError::Failed)?;
    match outcome {
        ActionOutcome::Success(ActionResult::Write(_)) => Ok(()),
        ActionOutcome::Success(_) => Err(ReleaseAgentWriteLeaseError::Invalid),
        ActionOutcome::Failure(failure) => match failure.code {
            StructuredErrorCode::SessionNotFound | StructuredErrorCode::LeaseConflict => Ok(()),
            _ => Err(ReleaseAgentWriteLeaseError::Failed),
        },
    }
}

/// Why [`release_agent_write_lease`] could not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReleaseAgentWriteLeaseError {
    /// The session id was not one a terminal session could be named by.
    #[error("InvalidExecutionId")]
    Invalid,
    /// The terminal host refused cleanup.
    #[error("TerminalLeaseCleanupFailed")]
    Failed,
}

/// Runs one TTY `shell.run` call.
pub async fn call_tty_run(
    input: Input,
    ctx: ShellExecutionContext<'_>,
    wiring: &mut ShellTerminalWiring<'_, '_>,
) -> Result<ShellCallResult, ShellCallError> {
    let command = input
        .command
        .as_deref()
        .ok_or_else(|| ShellCallError::Unavailable(super::errors::unavailable()))?;
    let cwd = resolve_cwd(input.cwd.as_deref(), ctx.tool)
        .await
        .map_err(ShellCallError::Runtime)?;
    let shell = tty_shell(&input, ctx.login_shell, ctx.target_os)
        .map_err(|error| ShellCallError::Runtime(runtime_failure(&error)))?;
    let environment = tty_command_environment(ctx.login_shell, &shell, ctx.target_os)
        .map_err(|error| ShellCallError::Runtime(runtime_failure(&error)))?;
    require_tty_shell_authority(&ctx, command, &cwd, environment)?;
    ctx.runtime
        .reserve_tty_capacity()
        .map_err(|error| ShellCallError::Runtime(runtime_failure(&error)))?;
    let mut capacity_reserved = true;
    let cwd_abs = AbsolutePath::new(cwd.display().to_string())
        .map_err(|_| ShellCallError::Runtime(runtime_failure(&InvalidRequestError)))?;
    let cwd_text = AuthorityText::new(cwd.display().to_string())
        .map_err(|_| ShellCallError::Runtime(runtime_failure(&InvalidRequestError)))?;
    let workspace_root = AuthorityText::new(wiring.workspace_root.as_str().to_owned())
        .map_err(|_| ShellCallError::Runtime(runtime_failure(&InvalidRequestError)))?;
    let preparation = AuthorityPreparation {
        principal: Principal {
            profile_user: wiring.profile_user.clone(),
            durable_session_id: wiring.durable_session_id.clone(),
            workspace_root,
            cwd: cwd_text,
            transport_role: wiring.transport_role,
            backend: Backend::Native,
            lifetime: TerminalLifetime::Session,
        },
        actor: ActorRole::Agent,
        controls: AllowedControls::full(),
        repeated_probes: Vec::new(),
    };
    let mut proof_source = EntropyProofSource(wiring.entropy);
    let persistence = mint_start_persistence(&mut proof_source, preparation).map_err(map_unmintable_authority)?;
    let first_slice_ms = drain::first_slice_ms(input.yield_time_ms);
    let wait = match NonZeroU32::new(first_slice_ms) {
        None => StartWait::Started,
        Some(yield_ms) => StartWait::Until {
            condition: ReturnCondition::Exit,
            ceiling_ms: NonZeroU64::from(yield_ms),
        },
    };
    let command_text =
        CommandText::new(command).map_err(|_| ShellCallError::Runtime(runtime_failure(&InvalidRequestError)))?;
    let timeout = input.timeout_ms.and_then(|value| SessionTimeout::new(value).ok());
    let start = StartRequest::new(
        cwd_abs,
        StartTarget::Command {
            command: command_text,
            wait,
        },
        shell,
        Backend::Native,
        timeout,
        None,
        Some(persistence),
    )
    .map_err(|_| ShellCallError::Runtime(runtime_failure(&InvalidRequestError)))?;
    let executed = execute_terminal(wiring, ActionRequest::Start(Box::new(start)))
        .await
        .map_err(map_execute_error)?;
    let started = match executed {
        ActionOutcome::Failure(failure) => {
            ctx.runtime.release_tty_capacity();
            return Err(clone_terminal_failure(failure));
        }
        ActionOutcome::Success(ActionResult::Start(value)) => value,
        ActionOutcome::Success(_) => {
            ctx.runtime.release_tty_capacity();
            return Err(ShellCallError::Runtime(runtime_failure(&InvalidTerminalResultError)));
        }
    };
    let session_id = started.session.session_id.as_str().to_owned();
    let cwd_display = cwd.display().to_string();
    let mut published = false;
    let mut registered_early = false;
    let runtime = Arc::clone(&ctx.runtime);
    let result = async {
        let initial_state = managed_observer::snapshot_state(&started.session, Some(started.outcome));
        let mut sliced = TtyDrain {
            wiring: &mut *wiring,
            ctx: &ctx,
            session_id: &session_id,
            registration: Registration::Pending {
                command,
                cwd: &cwd_display,
            },
            repainted: false,
        };
        let waited = drain::finish_wait(&mut sliced, initial_state, input.yield_time_ms).await;
        let screen = sliced.final_screen();
        if matches!(sliced.registration, Registration::Done) {
            registered_early = true;
            capacity_reserved = false;
        }
        let state = waited?;
        let observed = observe_tty(
            wiring,
            &ctx,
            &session_id,
            state,
            ctx.runtime.tty_cursor_for(&session_id),
            screen,
        )
        .await?;
        finalize_completed_tty(wiring, &session_id, observed.state).await?;
        let prepared = ctx
            .runtime
            .register_tty(TtyUpdate {
                execution_id: session_id.clone(),
                command: command.to_owned(),
                cwd: Some(cwd_display.clone()),
                state: observed.state,
                output: observed.output,
                replay_output: Some(observed.replay_output),
                next_cursor: Some(observed.next_cursor),
                output_incomplete: observed.output_incomplete,
                error_name: observed.timed_out.then(|| TIMEOUT_EXPIRED.to_owned()),
                max_output_bytes: ctx.max_command_output_bytes,
                published_running: observed.state == SnapshotState::Running,
                capacity_reserved: !registered_early,
                replay_capability: Arc::clone(&ctx.replay_capability),
            })
            .await
            .map_err(|error| ShellCallError::Runtime(runtime_failure(&error)))?;
        capacity_reserved = false;
        published = true;
        finish_tty(ctx, prepared, FinishAction::Command, None)
    }
    .await;
    if !published {
        close_tty_best_effort(wiring, &session_id).await;
        if registered_early {
            runtime.discard_unpublished_tty(&session_id).await;
        }
    }
    if capacity_reserved {
        runtime.release_tty_capacity();
    }
    result
}

/// Runs one TTY `shell.interact` call.
pub async fn call_tty_interact(
    input: Input,
    ctx: ShellExecutionContext<'_>,
    wiring: &mut ShellTerminalWiring<'_, '_>,
    yield_time_ms: u32,
) -> Result<ShellCallResult, ShellCallError> {
    let session_id = input
        .session_id
        .as_deref()
        .ok_or_else(|| ShellCallError::Unavailable(super::errors::unavailable()))?;
    ensure_owned_tty_indexed(&ctx, wiring, session_id).await?;
    if ctx.runtime.is_tombstone(session_id) {
        return Err(ShellCallError::Runtime(runtime_failure(&ExecutionTerminalError)));
    }
    let lost = ctx.runtime.state_for(session_id) == Some(SnapshotState::Lost);
    let mut state = SnapshotState::Running;
    if lost {
        return finish_terminal_tty_interact(ctx, session_id).await;
    }
    let mut accepted_bytes = None;
    if input.sends_input() {
        let session = tty_session(session_id)?;
        let ready = execute_authorized_terminal(wiring, &session, wait_started_request(&session))
            .await
            .map_err(map_execute_error)?;
        let ready_result = match ready {
            ActionOutcome::Failure(failure) => return Err(clone_terminal_failure(failure)),
            ActionOutcome::Success(ActionResult::Wait(value)) => value,
            ActionOutcome::Success(_) => {
                return Err(ShellCallError::Runtime(runtime_failure(&InvalidTerminalResultError)));
            }
        };
        if ready_result.session.lifecycle != Lifecycle::Running {
            return Err(ShellCallError::Runtime(runtime_failure(&TerminalNotReadyError)));
        }
        if wiring.cancel.is_cancelled() {
            return Err(ShellCallError::Cancelled);
        }
        let mut release_needed = true;
        let write_result: Result<(), ShellCallError> = async {
            let acquired = execute_settled_authorized_terminal(wiring, &session, write_acquire_request(&session))
                .await
                .map_err(map_execute_error)?;
            match acquired {
                ActionOutcome::Failure(failure) => return Err(clone_terminal_failure(failure)),
                ActionOutcome::Success(ActionResult::Write(_)) => {}
                ActionOutcome::Success(_) => {
                    return Err(ShellCallError::Runtime(runtime_failure(&InvalidTerminalResultError)));
                }
            }
            for payload in input.writes() {
                let used = execute_authorized_terminal(wiring, &session, write_use_request(&session, payload))
                    .await
                    .map_err(map_execute_error)?;
                let accepted = match used {
                    ActionOutcome::Failure(failure) => return Err(clone_terminal_failure(failure)),
                    ActionOutcome::Success(ActionResult::Write(value)) => value.accepted_bytes(),
                    ActionOutcome::Success(_) => {
                        return Err(ShellCallError::Runtime(runtime_failure(&InvalidTerminalResultError)));
                    }
                };
                accepted_bytes = Some(accepted_bytes.unwrap_or(0) + accepted);
            }
            let released = execute_settled_authorized_terminal(wiring, &session, write_release_request(&session))
                .await
                .map_err(map_execute_error)?;
            let facts = match released {
                ActionOutcome::Failure(failure) => return Err(clone_terminal_failure(failure)),
                ActionOutcome::Success(ActionResult::Write(value)) => value.session().clone(),
                ActionOutcome::Success(_) => {
                    return Err(ShellCallError::Runtime(runtime_failure(&InvalidTerminalResultError)));
                }
            };
            release_needed = false;
            state = managed_observer::snapshot_state(&facts, None);
            Ok(())
        }
        .await;
        if release_needed {
            release_tty_lease(wiring, session_id).await;
        }
        write_result?;
        if wiring.cancel.is_cancelled() {
            return Err(ShellCallError::Cancelled);
        }
    }
    let waiter_id = ctx
        .runtime
        .reserve_external_wait(session_id)
        .map_err(|error| ShellCallError::Runtime(runtime_failure(&error)))?;
    let observed = async {
        let mut screen = ScreenRead::WhenRepainted;
        if state == SnapshotState::Running && yield_time_ms != 0 {
            let mut sliced = TtyDrain {
                wiring: &mut *wiring,
                ctx: &ctx,
                session_id,
                registration: Registration::Published,
                repainted: false,
            };
            state = drain::wait_sliced(&mut sliced, yield_time_ms).await?;
            screen = sliced.final_screen();
        }
        if accepted_bytes.is_some() && yield_time_ms == 0 {
            wiring.timer.sleep(Duration::from_millis(100)).await;
        }
        observe_tty(
            wiring,
            &ctx,
            session_id,
            state,
            ctx.runtime.tty_cursor_for(session_id),
            screen,
        )
        .await
    }
    .await;
    if ctx.runtime.external_wait_preempted(session_id, waiter_id) {
        ctx.runtime.release_external_wait(session_id, waiter_id);
        return Err(ShellCallError::Runtime(runtime_failure(&WaitPreemptedError)));
    }
    ctx.runtime.release_external_wait(session_id, waiter_id);
    let observed = observed?;
    finalize_completed_tty(wiring, session_id, observed.state).await?;
    let prepared = ctx
        .runtime
        .update_tty(TtyUpdate {
            execution_id: session_id.to_owned(),
            command: String::new(),
            cwd: None,
            state: observed.state,
            output: observed.output,
            replay_output: Some(observed.replay_output),
            next_cursor: Some(observed.next_cursor),
            output_incomplete: observed.output_incomplete,
            error_name: observed.timed_out.then(|| TIMEOUT_EXPIRED.to_owned()),
            max_output_bytes: ctx.max_command_output_bytes,
            published_running: true,
            capacity_reserved: false,
            replay_capability: Arc::clone(&ctx.replay_capability),
        })
        .await
        .map_err(|error| ShellCallError::Runtime(runtime_failure(&error)))?;
    finish_tty(ctx, prepared, FinishAction::Command, accepted_bytes)
}

/// Runs one TTY `shell.stop` call.
pub async fn call_tty_stop(
    input: Input,
    ctx: ShellExecutionContext<'_>,
    wiring: &mut ShellTerminalWiring<'_, '_>,
) -> Result<ShellCallResult, ShellCallError> {
    let session_id = input
        .session_id
        .as_deref()
        .ok_or_else(|| ShellCallError::Unavailable(super::errors::unavailable()))?;
    ensure_owned_tty_indexed(&ctx, wiring, session_id).await?;
    ctx.runtime.preempt_wait(session_id);
    let session = tty_session(session_id)?;
    let signaled = execute_authorized_terminal(wiring, &session, signal_request(&session, input.force))
        .await
        .map_err(map_execute_error)?;
    match signaled {
        ActionOutcome::Failure(failure) => return Err(clone_terminal_failure(failure)),
        ActionOutcome::Success(ActionResult::Signal(_)) => {}
        ActionOutcome::Success(_) => {
            return Err(ShellCallError::Runtime(runtime_failure(&InvalidTerminalResultError)));
        }
    }
    let wait_result = wait_exit(wiring, &session, 2_000).await?;
    let stopped_status = status_from_outcome(wait_result.outcome);
    let observed = observe_tty(
        wiring,
        &ctx,
        session_id,
        managed_observer::snapshot_state(&wait_result.session, Some(wait_result.outcome)),
        ctx.runtime.tty_cursor_for(session_id),
        ScreenRead::WhenRepainted,
    )
    .await?;
    let closed = execute_authorized_terminal(wiring, &session, close_request(&session, input.force))
        .await
        .map_err(map_execute_error)?;
    match closed {
        ActionOutcome::Failure(failure) => return Err(clone_terminal_failure(failure)),
        ActionOutcome::Success(ActionResult::Close(_)) => {}
        ActionOutcome::Success(_) => {
            return Err(ShellCallError::Runtime(runtime_failure(&InvalidTerminalResultError)));
        }
    }
    let prepared = ctx
        .runtime
        .update_tty(TtyUpdate {
            execution_id: session_id.to_owned(),
            command: String::new(),
            cwd: None,
            state: SnapshotState::Stopped(stopped_status),
            output: observed.output,
            replay_output: Some(observed.replay_output),
            next_cursor: Some(observed.next_cursor),
            output_incomplete: observed.output_incomplete,
            error_name: observed.timed_out.then(|| TIMEOUT_EXPIRED.to_owned()),
            max_output_bytes: ctx.max_command_output_bytes,
            published_running: true,
            capacity_reserved: false,
            replay_capability: Arc::clone(&ctx.replay_capability),
        })
        .await
        .map_err(|error| ShellCallError::Runtime(runtime_failure(&error)))?;
    finish_tty(ctx, prepared, FinishAction::Stop, None)
}

/// Brings one owned TTY entry into the registry when it was started elsewhere.
pub async fn ensure_owned_tty_indexed(
    ctx: &ShellExecutionContext<'_>,
    wiring: &mut ShellTerminalWiring<'_, '_>,
    session_id: &str,
) -> Result<(), ShellCallError> {
    if ctx.runtime.state_for(session_id).is_some() {
        return Ok(());
    }
    let mut observer = observer(wiring, ctx);
    let synced = observer.sync_owned().await;
    if ctx.runtime.state_for(session_id).is_none()
        && let Ok(session) = SessionId::new(session_id)
        && observer.index_ended_owner(&session).await.map_err(map_observe_error)?
    {
        return Ok(());
    }
    synced.map_err(map_observe_error)
}

/// Refreshes one TTY entry before stop when the registry may be stale.
pub async fn refresh_tty_execution(
    ctx: &ShellExecutionContext<'_>,
    wiring: &mut ShellTerminalWiring<'_, '_>,
    session_id: &str,
    command: &str,
) -> Result<(), ShellCallError> {
    let mut observer = observer(wiring, ctx);
    observer.refresh(session_id, command).await.map_err(map_observe_error)?;
    Ok(())
}

/// Answers an interact against a TTY session that was lost, from what the
/// registry already holds, since there is no receiver left to write to or
/// wait on.
async fn finish_terminal_tty_interact(
    ctx: ShellExecutionContext<'_>,
    session_id: &str,
) -> Result<ShellCallResult, ShellCallError> {
    let prepared = ctx
        .runtime
        .update_tty(TtyUpdate {
            execution_id: session_id.to_owned(),
            command: String::new(),
            cwd: None,
            state: SnapshotState::Lost,
            output: Vec::new(),
            replay_output: None,
            next_cursor: None,
            output_incomplete: false,
            error_name: None,
            max_output_bytes: ctx.max_command_output_bytes,
            published_running: true,
            capacity_reserved: false,
            replay_capability: Arc::clone(&ctx.replay_capability),
        })
        .await
        .map_err(|error| ShellCallError::Runtime(runtime_failure(&error)))?;
    finish_tty(ctx, prepared, FinishAction::Command, None)
}

/// Finishes a stop against a TTY session that is already terminal.
pub async fn finish_terminal_tty_stop(
    ctx: ShellExecutionContext<'_>,
    wiring: &mut ShellTerminalWiring<'_, '_>,
    session_id: &str,
    state: SnapshotState,
) -> Result<ShellCallResult, ShellCallError> {
    finalize_completed_tty(wiring, session_id, state).await?;
    let prepared = ctx
        .runtime
        .update_tty(TtyUpdate {
            execution_id: session_id.to_owned(),
            command: String::new(),
            cwd: None,
            state,
            output: Vec::new(),
            replay_output: None,
            next_cursor: None,
            output_incomplete: false,
            error_name: None,
            max_output_bytes: ctx.max_command_output_bytes,
            published_running: true,
            capacity_reserved: false,
            replay_capability: Arc::clone(&ctx.replay_capability),
        })
        .await
        .map_err(|error| ShellCallError::Runtime(runtime_failure(&error)))?;
    finish_tty(ctx, prepared, FinishAction::Stop, None)
}

/// Which shell a TTY run executes under.
pub fn tty_shell(
    input: &Input,
    configured_login_shell: Option<&Path>,
    target_os: TargetOs,
) -> Result<ShellSpec, TtyShellError> {
    if let Some(shell) = input.shell.as_ref() {
        return Ok(ShellSpec::Executable {
            path: ShellPath::new(shell.path.clone()).map_err(|_| TtyShellError::InvalidShell)?,
            clean_start: shell.clean_start,
        });
    }
    ShellSpec::try_from(shell_invocation::profile_shell(
        configured_login_shell,
        input.profile.unwrap_or(trogonai_harness_contracts::ShellProfile::User),
        target_os,
    )?)
    .map_err(TtyShellError::Text)
}

/// Why [`tty_shell`] could not settle a shell.
#[derive(Debug, thiserror::Error)]
pub enum TtyShellError {
    /// The explicit shell path was not bounded text.
    #[error("InvalidShell")]
    InvalidShell,
    /// The profile or login shell could not be resolved.
    #[error(transparent)]
    Invocation(#[from] InvocationError),
    /// A resolved shell path could not be bounded for a request.
    #[error(transparent)]
    Text(#[from] NotBoundedText),
}

fn tty_command_environment(
    configured_login_shell: Option<&Path>,
    shell: &ShellSpec,
    target_os: TargetOs,
) -> Result<CommandEnvironment, InvocationError> {
    let permission_spec = match shell {
        ShellSpec::UserLogin => PermissionShellSpec::UserLogin,
        ShellSpec::Executable { path, clean_start } => PermissionShellSpec::Executable {
            path: PathBuf::from(path.as_str()),
            clean_start: *clean_start,
        },
    };
    shell_invocation::shell_environment_for_spec(configured_login_shell, &permission_spec, target_os)
}

fn require_tty_shell_authority(
    ctx: &ShellExecutionContext<'_>,
    command: &str,
    cwd: &Path,
    environment: CommandEnvironment,
) -> Result<(), ShellCallError> {
    let authority = ctx
        .authority
        .as_ref()
        .ok_or_else(|| ShellCallError::Runtime(runtime_failure(&CommandAuthorityContextMismatchError)))?;
    let CommandExecutionAuthority::ShellAllowed { fingerprint, .. } = authority else {
        return Err(ShellCallError::Runtime(runtime_failure(&CommandAdmissionChangedError)));
    };
    let command_ctx = CommandContext {
        command: command.to_owned(),
        resolved_cwd: cwd.display().to_string(),
        background: false,
        target_os: ctx.target_os,
        environment,
        execution_mode: CommandExecutionMode::Tty,
        startup: StartupApproval::Unbound,
    };
    if !fingerprint.matches(&command_ctx) {
        return Err(ShellCallError::Runtime(runtime_failure(
            &CommandAuthorityContextMismatchError,
        )));
    }
    Ok(())
}

async fn execute_terminal(
    wiring: &mut ShellTerminalWiring<'_, '_>,
    request: ActionRequest,
) -> Result<ActionOutcome, ExecuteTerminalError> {
    Ok(action_executor::execute(wiring.terminal_client, Some(wiring.cancel), request).await)
}

async fn execute_authorized_terminal(
    wiring: &mut ShellTerminalWiring<'_, '_>,
    session_id: &SessionId,
    request: ActionRequest,
) -> Result<ActionOutcome, ExecuteTerminalError> {
    let authority = reload_terminal_authority(wiring, session_id).await?;
    execute_terminal(wiring, attach_authority(request, authority.claim().clone())?).await
}

async fn execute_settled_authorized_terminal(
    wiring: &mut ShellTerminalWiring<'_, '_>,
    session_id: &SessionId,
    request: ActionRequest,
) -> Result<ActionOutcome, ExecuteTerminalError> {
    let authority = reload_terminal_authority(wiring, session_id).await?;
    let request = attach_authority(request, authority.claim().clone())?;
    let settlement = CancelToken::new();
    let started = wiring.clock.elapsed();
    let mut budget = std::pin::pin!(wiring.timer.sleep(CONTROL_SETTLEMENT_BUDGET));
    let mut execution = std::pin::pin!(action_executor::execute(
        wiring.terminal_client,
        Some(&settlement),
        request,
    ));
    let outcome = poll_fn(|cx| {
        if !settlement.is_cancelled()
            && (wiring.clock.elapsed().saturating_sub(started) >= CONTROL_SETTLEMENT_BUDGET
                || budget.as_mut().poll(cx).is_ready())
        {
            settlement.cancel();
        }
        execution.as_mut().poll(cx)
    })
    .await;
    if settlement.is_cancelled() {
        return Err(ExecuteTerminalError(
            ExecuteTerminalCauseError::ControlSettlementExpired,
        ));
    }
    Ok(outcome)
}

async fn reload_terminal_authority(
    wiring: &mut ShellTerminalWiring<'_, '_>,
    session_id: &SessionId,
) -> Result<trogonai_harness_terminal::operation::HeldClaim, ExecuteTerminalError> {
    trogonai_harness_terminal::store::profile_store::reload_owner_authority_claim(
        wiring.owner,
        OwnerAuthorityReload {
            terminal_session_id: session_id.clone(),
            profile_user: wiring.profile_user.clone(),
            durable_session_id: wiring.durable_session_id.clone(),
            workspace_root: AuthorityText::new(wiring.workspace_root.as_str().to_owned())
                .map_err(|_| AUTHORITY_UNAVAILABLE)?,
            transport_role: wiring.transport_role,
            actor: ActorRole::Agent,
        },
    )
    .await
    .map_err(|_| AUTHORITY_UNAVAILABLE)
}

fn attach_authority(request: ActionRequest, authority: AuthorityClaim) -> Result<ActionRequest, ExecuteTerminalError> {
    Ok(match request {
        ActionRequest::Read(mut value) => {
            value.authority = Some(authority);
            ActionRequest::Read(value)
        }
        ActionRequest::Write(mut value) => {
            value.authority = Some(authority);
            ActionRequest::Write(value)
        }
        ActionRequest::Wait(mut value) => {
            value.authority = Some(authority);
            ActionRequest::Wait(value)
        }
        ActionRequest::Signal(mut value) => {
            value.authority = Some(authority);
            ActionRequest::Signal(value)
        }
        ActionRequest::Close(mut value) => {
            value.authority = Some(authority);
            ActionRequest::Close(value)
        }
        ActionRequest::Screen(mut value) => {
            value.authority = Some(authority);
            ActionRequest::Screen(value)
        }
        ActionRequest::Start(_) | ActionRequest::Inspect(_) | ActionRequest::List(_) | ActionRequest::Resize(_) => {
            return Err(INVALID_REQUEST);
        }
    })
}

fn clone_terminal_failure(failure: StructuredError) -> ShellCallError {
    if failure.code == StructuredErrorCode::Cancelled {
        return ShellCallError::Cancelled;
    }
    #[derive(serde::Serialize)]
    struct Document<'a> {
        failure: &'a StructuredError,
    }
    let body = serde_json::to_string(&Document { failure: &failure })
        .unwrap_or_else(|_| runtime_failure(&InvalidTerminalResultError));
    ShellCallError::TerminalFailure(body)
}

async fn release_tty_lease(wiring: &mut ShellTerminalWiring<'_, '_>, session_id: &str) {
    if release_agent_write_lease(wiring, session_id).await.is_ok() {
        return;
    }
    trace_log!(
        wiring.tracer,
        TRACE_SCOPE,
        "TTY write lease release failed session_id={session_id}"
    );
}

async fn finalize_completed_tty(
    wiring: &mut ShellTerminalWiring<'_, '_>,
    session_id: &str,
    state: SnapshotState,
) -> Result<(), ShellCallError> {
    if !matches!(state, SnapshotState::Completed(_)) {
        return Ok(());
    }
    let session = tty_session(session_id)?;
    let closed = execute_authorized_terminal(wiring, &session, close_request(&session, false))
        .await
        .map_err(map_execute_error)?;
    match closed {
        ActionOutcome::Failure(_) => Err(ShellCallError::Runtime(runtime_failure(&TerminalCloseFailedError))),
        ActionOutcome::Success(ActionResult::Close(_)) => Ok(()),
        ActionOutcome::Success(_) => Err(ShellCallError::Runtime(runtime_failure(&InvalidTerminalResultError))),
    }
}

async fn close_tty_best_effort(wiring: &mut ShellTerminalWiring<'_, '_>, session_id: &str) {
    let Ok(session) = SessionId::new(session_id) else {
        return;
    };
    let closed = execute_settled_authorized_terminal(
        wiring,
        &session,
        ActionRequest::Close(CloseRequest {
            session_id: session.clone(),
            policy: ClosePolicy::Force,
            authority: None,
        }),
    )
    .await;
    if matches!(closed, Ok(ActionOutcome::Success(ActionResult::Close(_)))) {
        return;
    }
    trace_log!(
        wiring.tracer,
        TRACE_SCOPE,
        "unpublished TTY cleanup failed session_id={session_id}"
    );
}

fn observer<'a, 'w, 'client>(
    wiring: &'a mut ShellTerminalWiring<'w, 'client>,
    ctx: &'a ShellExecutionContext<'_>,
) -> Observer<'a, 'client> {
    Observer {
        terminal_client: wiring.terminal_client,
        managed_runtime: &ctx.runtime,
        owner: wiring.owner,
        replay_capability: Arc::clone(&ctx.replay_capability),
        profile_user: wiring.profile_user.clone(),
        durable_session_id: wiring.durable_session_id.clone(),
        workspace_root: wiring.workspace_root.clone(),
        transport_role: wiring.transport_role,
        max_output_bytes: ctx.max_command_output_bytes,
        entropy: wiring.entropy,
        clock: wiring.clock,
        timer: wiring.timer,
        cancel: wiring.cancel,
        tracer: wiring.tracer,
    }
}

async fn observe_tty<'a, 'w, 'client>(
    wiring: &'a mut ShellTerminalWiring<'w, 'client>,
    ctx: &'a ShellExecutionContext<'_>,
    session_id: &str,
    state: SnapshotState,
    previous_cursor: Option<TtyCursor>,
    screen: ScreenRead,
) -> Result<managed_observer::Observation, ShellCallError> {
    let session = tty_session(session_id)?;
    observer(wiring, ctx)
        .observe(&session, state, previous_cursor, screen)
        .await
        .map_err(map_observe_error)
}

/// Parses the id of a TTY session this registry handed out.
fn tty_session(session_id: &str) -> Result<SessionId, ShellCallError> {
    SessionId::new(session_id).map_err(|_| ShellCallError::Runtime(runtime_failure(&InvalidBackendError)))
}

/// Waits up to `ceiling_ms` for a session to exit.
async fn wait_exit(
    wiring: &mut ShellTerminalWiring<'_, '_>,
    session: &SessionId,
    ceiling_ms: u32,
) -> Result<Box<WaitResult>, ShellCallError> {
    let waited = execute_authorized_terminal(wiring, session, wait_exit_request(session, ceiling_ms))
        .await
        .map_err(map_execute_error)?;
    match waited {
        ActionOutcome::Failure(failure) => Err(clone_terminal_failure(failure)),
        ActionOutcome::Success(ActionResult::Wait(value)) => Ok(value),
        ActionOutcome::Success(_) => Err(ShellCallError::Runtime(runtime_failure(&InvalidTerminalResultError))),
    }
}

/// Where a waiting TTY session stands in the registry.
enum Registration<'a> {
    /// A run still in its first wait, not in the registry yet.
    Pending { command: &'a str, cwd: &'a str },
    /// A run that entered the registry during its first wait, unpublished, taking its reserved
    /// capacity.
    Done,
    /// A session the model already knows about.
    Published,
}

/// A TTY wait that reads the session's output into the registry between slices.
///
/// A run is not in the registry until its first wait is over, so a run that is still waiting
/// enters it on the first read, without being published as running and without anything being
/// delivered; the result at the end of the wait publishes and delivers it as before.
struct TtyDrain<'a, 'w, 'client, 'c> {
    wiring: &'a mut ShellTerminalWiring<'w, 'client>,
    ctx: &'a ShellExecutionContext<'c>,
    session_id: &'a str,
    registration: Registration<'a>,
    /// Whether output read here repainted the screen.
    repainted: bool,
}

impl TtyDrain<'_, '_, '_, '_> {
    /// How the read at the end of the wait shows the screen: reads partway through do not keep
    /// the screen they saw, so if one repainted it, the end shows it even when its own bytes do not.
    fn final_screen(&self) -> ScreenRead {
        if self.repainted {
            ScreenRead::Always
        } else {
            ScreenRead::WhenRepainted
        }
    }
}

impl SlicedWait for TtyDrain<'_, '_, '_, '_> {
    async fn wait(&mut self, ceiling_ms: u32) -> Result<SnapshotState, ShellCallError> {
        let session = tty_session(self.session_id)?;
        let value = wait_exit(self.wiring, &session, ceiling_ms).await?;
        Ok(managed_observer::snapshot_state(&value.session, Some(value.outcome)))
    }

    async fn drain(&mut self, state: SnapshotState) -> Result<(), ShellCallError> {
        let runtime = &self.ctx.runtime;
        let mut observed = observe_tty(
            self.wiring,
            self.ctx,
            self.session_id,
            state,
            runtime.tty_cursor_for(self.session_id),
            ScreenRead::Never,
        )
        .await?;
        mid_wait_view(&mut observed, &mut self.repainted);
        let (command, cwd) = match self.registration {
            Registration::Pending { command, cwd } => (command.to_owned(), Some(cwd.to_owned())),
            Registration::Done | Registration::Published => (String::new(), None),
        };
        let pending = cwd.is_some();
        let update = TtyUpdate {
            execution_id: self.session_id.to_owned(),
            command,
            cwd,
            state: observed.state,
            output: observed.output,
            replay_output: Some(observed.replay_output),
            next_cursor: Some(observed.next_cursor),
            output_incomplete: observed.output_incomplete,
            error_name: observed.timed_out.then(|| TIMEOUT_EXPIRED.to_owned()),
            max_output_bytes: self.ctx.max_command_output_bytes,
            published_running: matches!(self.registration, Registration::Published),
            capacity_reserved: pending,
            replay_capability: Arc::clone(&self.ctx.replay_capability),
        };
        let result = if pending {
            let prepared = runtime.register_tty(update).await;
            prepared.and_then(|prepared| {
                self.registration = Registration::Done;
                runtime.cancel_delivery(&prepared.snapshot.execution_id, prepared.reservation_id)
            })
        } else {
            runtime.refresh_tty(update).await
        };
        result.map_err(|error| ShellCallError::Runtime(runtime_failure(&error)))
    }
}

/// Turns a read partway through a wait into what the registry may take before the wait ends.
///
/// The read stays running even if the session has exited: a finished entry seals its replay, and
/// the read at the end of the wait still has the last bytes to add. Once any read has repainted
/// the screen, the bytes are not output to show, even a read that only continues an escape
/// sequence; the screen at the end is.
fn mid_wait_view(observed: &mut managed_observer::Observation, repainted: &mut bool) {
    observed.state = SnapshotState::Running;
    *repainted |= observed.repainted;
    if *repainted {
        observed.output.clear();
    }
}

fn finish_tty(
    ctx: ShellExecutionContext<'_>,
    prepared: PreparedSnapshot,
    action: FinishAction,
    accepted_bytes: Option<u32>,
) -> Result<ShellCallResult, ShellCallError> {
    if let Some(count) = accepted_bytes {
        let (body, metadata) = finish_prepared_with_accepted(
            &ctx.runtime,
            prepared,
            count,
            ctx.max_tool_result_bytes,
            ctx.publish_tool_result_memory,
            ctx.publish_command_result,
            ctx.result_commit_sink,
        )?;
        return Ok(ShellCallResult {
            body,
            is_error: false,
            metadata,
        });
    }
    let (body, is_error, metadata) = finish_prepared(
        &ctx.runtime,
        prepared,
        action,
        ctx.max_tool_result_bytes,
        ctx.publish_tool_result_memory,
        ctx.publish_command_result,
        ctx.result_commit_sink,
    )?;
    Ok(ShellCallResult {
        body,
        is_error,
        metadata,
    })
}

fn wait_started_request(session: &SessionId) -> ActionRequest {
    ActionRequest::Wait(WaitRequest {
        session_id: session.clone(),
        return_when: ReturnCondition::Started,
        safety_ceiling_ms: const { NonZeroU64::new(20_000).expect("twenty seconds is not zero") },
        authority: None,
    })
}

fn wait_exit_request(session: &SessionId, ceiling_ms: u32) -> ActionRequest {
    ActionRequest::Wait(WaitRequest {
        session_id: session.clone(),
        return_when: ReturnCondition::Exit,
        safety_ceiling_ms: NonZeroU32::new(ceiling_ms).map_or(NonZeroU64::MIN, NonZeroU64::from),
        authority: None,
    })
}

fn write_acquire_request(session: &SessionId) -> ActionRequest {
    ActionRequest::Write(WriteRequest {
        session_id: session.clone(),
        intent: WriteIntent::Acquire,
        authority: None,
    })
}

fn write_release_request(session: &SessionId) -> ActionRequest {
    ActionRequest::Write(WriteRequest {
        session_id: session.clone(),
        intent: WriteIntent::Release,
        authority: None,
    })
}

fn write_use_request(session: &SessionId, payload: WritePayload) -> ActionRequest {
    ActionRequest::Write(WriteRequest {
        session_id: session.clone(),
        intent: WriteIntent::Use(payload),
        authority: None,
    })
}

fn signal_request(session: &SessionId, force: bool) -> ActionRequest {
    ActionRequest::Signal(SignalRequest {
        session_id: session.clone(),
        signal: if force { Signal::Kill } else { Signal::Terminate },
        authority: None,
    })
}

fn close_request(session: &SessionId, force: bool) -> ActionRequest {
    ActionRequest::Close(CloseRequest {
        session_id: session.clone(),
        policy: if force {
            ClosePolicy::Force
        } else {
            ClosePolicy::Graceful
        },
        authority: None,
    })
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("{0}")]
struct ExecuteTerminalError(ExecuteTerminalCauseError);

#[derive(Debug, Clone, Copy, thiserror::Error)]
enum ExecuteTerminalCauseError {
    #[error("TerminalAuthorityUnavailable")]
    AuthorityUnavailable,
    #[error("TerminalAuthorityUnavailable")]
    InvalidRequest,
    #[error("TerminalControlSettlementExpired")]
    ControlSettlementExpired,
}

impl ExecuteTerminalError {
    const AUTHORITY_UNAVAILABLE: Self = Self(ExecuteTerminalCauseError::AuthorityUnavailable);
    const INVALID_REQUEST: Self = Self(ExecuteTerminalCauseError::InvalidRequest);
}

fn map_execute_error(error: ExecuteTerminalError) -> ShellCallError {
    ShellCallError::Runtime(runtime_failure(&error))
}

fn map_observe_error(error: trogonai_harness_terminal::managed_observer::ObserveError) -> ShellCallError {
    if matches!(
        error,
        trogonai_harness_terminal::managed_observer::ObserveError::Cancelled
    ) {
        ShellCallError::Cancelled
    } else {
        ShellCallError::Runtime(runtime_failure(&error))
    }
}

fn map_unmintable_authority(error: UnmintableAuthority) -> ShellCallError {
    ShellCallError::Runtime(runtime_failure(&error))
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("InvalidRequest")]
struct InvalidRequestError;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("InvalidTerminalResult")]
struct InvalidTerminalResultError;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("ExecutionTerminal")]
struct ExecutionTerminalError;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("InvalidBackend")]
struct InvalidBackendError;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("TerminalNotReady")]
struct TerminalNotReadyError;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("WaitPreempted")]
struct WaitPreemptedError;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("CommandAuthorityContextMismatch")]
struct CommandAuthorityContextMismatchError;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("CommandAdmissionChanged")]
struct CommandAdmissionChangedError;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("TerminalCloseFailed")]
struct TerminalCloseFailedError;

#[cfg(test)]
mod tests;
