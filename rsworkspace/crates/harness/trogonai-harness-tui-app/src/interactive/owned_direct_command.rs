use super::*;

use std::num::NonZeroU64;
use trogonai_harness_permissions::login_shell::supported_login_shell;
use trogonai_harness_terminal::authority::{
    AllowedControls, AuthorityClaim, Principal, TerminalLifetime, TransportRole,
};
use trogonai_harness_terminal::operation::{AuthorityPreparation, ProofSource, mint_start_persistence};
use trogonai_harness_terminal::request::{
    ActionRequest, CloseRequest, ReadRequest, StartRequest, StartTarget, StartWait, WaitRequest,
};
use trogonai_harness_terminal::result::{ActionOutcome, ActionResult};
use trogonai_harness_terminal::shell::{Backend, ReturnCondition, ShellSpec};
use trogonai_harness_terminal::text::{AbsolutePath, AuthorityText};

/// The shell a direct command is pinned to.
///
/// The configured login shell is the raw password-database answer, which may name a shell
/// the terminal host cannot start (`/bin/sh` in many containers). Pinning it unchanged made
/// every direct command fail with `UnsupportedShell`, so it goes through the same fallback a
/// user-login request gets before it is pinned.
fn direct_command_shell(login_shell: Option<&Path>, target_os: TargetOs) -> Result<ShellSpec, String> {
    let Some(configured) = login_shell else {
        return Ok(ShellSpec::UserLogin);
    };
    let configured = &supported_login_shell(Some(configured), target_os).map_err(|error| error.to_string())?;
    Ok(ShellSpec::Executable {
        path: trogonai_harness_terminal::text::ShellPath::new(configured.to_string_lossy().into_owned())
            .map_err(|error| error.to_string())?,
        clean_start: false,
    })
}

pub(super) async fn run_direct_command(
    runtime: &owned_turn_runtime::NativeTurnRuntime,
    command: trogonai_harness_terminal::text::CommandText,
    cancel: &CancelToken,
) -> Result<(), String> {
    struct Proof<'a>(&'a dyn Entropy);
    impl ProofSource for Proof<'_> {
        fn proof_bytes(&mut self) -> [u8; 32] {
            let mut bytes = [0; 32];
            self.0.fill(&mut bytes);
            bytes
        }
    }
    let session_id = runtime
        .writable
        .lock()
        .map_err(|_| "writable session lock poisoned")?
        .as_ref()
        .ok_or("a direct command requires a writable session")?
        .active_id()
        .clone();
    let cwd = runtime.workspace_root.to_string_lossy().into_owned();
    let persistence = mint_start_persistence(
        &mut Proof(runtime.entropy.as_ref()),
        AuthorityPreparation {
            principal: Principal {
                profile_user: AuthorityText::new(
                    trogonai_harness_host_native::profile_user().ok_or("profile user is unavailable")?,
                )
                .map_err(|error| error.to_string())?,
                durable_session_id: session_id,
                workspace_root: AuthorityText::new(&cwd).map_err(|error| error.to_string())?,
                cwd: AuthorityText::new(&cwd).map_err(|error| error.to_string())?,
                transport_role: TransportRole::Interactive,
                backend: Backend::Native,
                lifetime: TerminalLifetime::Session,
            },
            actor: trogonai_harness_terminal::attention::ActorRole::Human,
            controls: AllowedControls::full(),
            repeated_probes: Vec::new(),
        },
    )
    .map_err(|error| error.to_string())?;
    let grant = persistence.grant();
    let authority = AuthorityClaim {
        principal: grant.principal().clone(),
        actor: grant.actor(),
        generation: grant.generation(),
        proof: persistence.proof(),
        process_owner: None,
    };
    let shell = direct_command_shell(runtime.login_shell.as_deref(), TargetOs::current())?;
    let start = StartRequest::new(
        AbsolutePath::new(cwd).map_err(|error| error.to_string())?,
        StartTarget::Command {
            command,
            wait: StartWait::Started,
        },
        shell,
        Backend::Native,
        None,
        None,
        Some(persistence),
    )
    .map_err(|error| error.to_string())?;
    let roots = trogonai_harness_host_native::private_state::NativePrivateRoots;
    let current_process = trogonai_harness_host_native::current_process::NativeCurrentProcess;
    let listeners = trogonai_harness_host_native::private_listener::NativePrivateListeners;
    let processes =
        trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(Tracer::disabled());
    let launcher = trogonai_harness_host_native::host_launch::NativeHostLauncher;
    let settlement = CancelToken::new();
    let host = trogonai_harness_terminal::client::ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: runtime.environment.as_ref(),
        listeners: &listeners,
        process_provider: &processes,
        host_launcher: &launcher,
        clock: runtime.clock_handle.as_ref(),
        timer: runtime.timer.as_ref(),
        cancel: &settlement,
    };
    let mut client = trogonai_harness_terminal::client::Runtime::new(&host);
    if cancel.is_cancelled() {
        return Ok(());
    }
    let start_host = trogonai_harness_terminal::client::ClientHost { cancel, ..host };
    let mut start_client = trogonai_harness_terminal::client::Runtime::new(&start_host);
    let started = match trogonai_harness_terminal::action_executor::execute(
        &mut start_client,
        Some(cancel),
        ActionRequest::Start(Box::new(start)),
    )
    .await
    {
        ActionOutcome::Success(ActionResult::Start(started)) => started,
        ActionOutcome::Failure(error)
            if error.code == trogonai_harness_terminal::result::StructuredErrorCode::Cancelled =>
        {
            return Ok(());
        }
        result => return Err(format!("direct command start failed: {result:?}")),
    };
    let terminal_id = started.session.session_id;
    let live_host = trogonai_harness_terminal::client::ClientHost { cancel, ..host };
    let mut live_client = trogonai_harness_terminal::client::Runtime::new(&live_host);
    let mut cursor = trogonai_harness_terminal::cursor::RawCursor::new(NonZeroU64::MIN, 0);
    let result = async {
        loop {
            if cancel.is_cancelled() {
                return Ok(());
            }
            let read = match trogonai_harness_terminal::action_executor::execute(
                &mut live_client,
                Some(cancel),
                ActionRequest::Read(ReadRequest {
                    session_id: terminal_id.clone(),
                    cursor,
                    authority: Some(authority.clone()),
                }),
            )
            .await
            {
                ActionOutcome::Success(ActionResult::Read(read)) => read,
                _ if cancel.is_cancelled() => return Ok(()),
                result => return Err(format!("direct command read failed: {result:?}")),
            };
            if !read.output().is_empty() {
                let mut transcript = runtime
                    .transcript
                    .lock()
                    .map_err(|_| "transcript runtime lock poisoned")?;
                let styles = transcript.store.command.command_output_render.styles;
                transcript
                    .write_command_output_chunk(
                        styles,
                        trogonai_harness_tooling::command_output::Stream::Stdout,
                        read.output(),
                        true,
                    )
                    .map_err(|error| error.to_string())?;
                transcript.render_requests.request(Reason::Transcript);
            }
            cursor = read
                .raw_range()
                .map_or(read.session().output.cursor(), |range| range.end());
            if read.session().lifecycle != trogonai_harness_terminal::lifecycle::Lifecycle::Running
                && read.session().lifecycle != trogonai_harness_terminal::lifecycle::Lifecycle::Starting
            {
                return Ok(());
            }
            match trogonai_harness_terminal::action_executor::execute(
                &mut live_client,
                Some(cancel),
                ActionRequest::Wait(WaitRequest {
                    session_id: terminal_id.clone(),
                    return_when: ReturnCondition::Exit,
                    safety_ceiling_ms: NonZeroU64::MIN.saturating_add(99),
                    authority: Some(authority.clone()),
                }),
            )
            .await
            {
                ActionOutcome::Success(ActionResult::Wait(_)) => {}
                _ if cancel.is_cancelled() => return Ok(()),
                result => return Err(format!("direct command wait failed: {result:?}")),
            }
        }
    }
    .await;
    let closed = trogonai_harness_terminal::action_executor::execute(
        &mut client,
        None,
        ActionRequest::Close(CloseRequest {
            session_id: terminal_id,
            policy: trogonai_harness_terminal::input::ClosePolicy::Force,
            authority: Some(authority),
        }),
    )
    .await;
    result?;
    if !matches!(closed, ActionOutcome::Success(ActionResult::Close(_))) {
        return Err(format!("direct command close failed: {closed:?}"));
    }
    let mut transcript = runtime
        .transcript
        .lock()
        .map_err(|_| "transcript runtime lock poisoned")?;
    let styles = transcript.store.command.command_output_render.styles;
    transcript
        .flush_command_output_summary(styles, true)
        .map_err(|error| error.to_string())?;
    transcript.render_requests.request(Reason::Transcript);
    Ok(())
}

#[cfg(test)]
mod tests;
