//! Running one decoded `shell` call through the managed execution runtime.

use std::time::Duration;

use trogonai_harness_contracts::CommandRun;
use trogonai_harness_tooling::command_admission::CommandExecutionAuthority;
use trogonai_harness_tooling::managed_execution::{
    EndedCommand, ManagedExecutionError, PreparedSnapshot, StartCapturedInput,
};
use trogonai_harness_tooling::managed_execution_contract::Backend;
use trogonai_harness_tooling::script_command::{command_not_started, command_run};
use trogonai_harness_tooling::shell_snapshot::{self, DirtyReason, ShellSnapshots, StartupNotice};

use super::arguments::effective_interact_yield_time;
use super::call_types::{ShellCallError, ShellCallResult, ShellExecutionContext};
use super::delivery::{FinishAction, TIMED_OUT, command_result, finish_prepared};
use super::errors::{runtime_failure, unavailable};
use super::input::{Action, Input};
use super::resolution::{command_environment, resolve_cwd};
use super::tty::{
    ShellTerminalWiring, call_tty_interact, call_tty_run, call_tty_stop, ensure_owned_tty_indexed,
    finish_terminal_tty_stop, refresh_tty_execution,
};

/// Dispatches one decoded call to its action handler.
///
/// # Errors
///
/// [`ShellCallError`] when the runtime refuses or the call was cancelled.
pub async fn call(
    input: Input,
    ctx: ShellExecutionContext<'_>,
    terminal: Option<&mut ShellTerminalWiring<'_, '_>>,
) -> Result<ShellCallResult, ShellCallError> {
    match input.action {
        Action::Run => call_run(input, ctx, terminal).await,
        Action::Interact => call_interact(input, ctx, terminal).await,
        Action::Stop => call_stop(input, ctx, terminal).await,
    }
}

/// Runs a command for the wait it asked for, and passes on a startup notice.
async fn call_run(
    input: Input,
    ctx: ShellExecutionContext<'_>,
    terminal: Option<&mut ShellTerminalWiring<'_, '_>>,
) -> Result<ShellCallResult, ShellCallError> {
    let (mut result, startup_notice) = if input.tty {
        let wiring = terminal.ok_or_else(|| ShellCallError::Unavailable(unavailable()))?;
        (call_tty_run(input, ctx, wiring).await?, None)
    } else {
        call_captured_run(input, ctx).await?
    };
    if let Some(notice) = startup_notice {
        result.body = with_notice(result.body, notice.as_str());
    }
    Ok(result)
}

/// Runs a command without a terminal, with the startup-files fallback notice
/// when this run is the first to learn of it.
async fn call_captured_run(
    input: Input,
    ctx: ShellExecutionContext<'_>,
) -> Result<(ShellCallResult, Option<StartupNotice>), ShellCallError> {
    if input.reload
        && let Some(owner) = shell_snapshot::installed()
    {
        owner.mark_dirty(DirtyReason::AgentReload);
    }
    let timeout_ms = match input.timeout_ms {
        Some(value) => Some(value),
        None => ctx.command_timeout_ms,
    };
    let prepared = ctx
        .runtime
        .start_captured(captured_input(&input, &ctx, timeout_ms).await?)
        .await
        .map_err(map_runtime_error)?;
    let result = finish(ctx, prepared, FinishAction::Command)?;
    let notice = shell_snapshot::installed().and_then(ShellSnapshots::take_result_notice);
    Ok((result, notice))
}

/// Runs a command for a code-mode program, which waits for it to end and could
/// not find it again afterwards.
///
/// The notice about startup files is left for the model's next command: the
/// program has nobody to pass it on to.
///
/// # Errors
///
/// Only that the call was cancelled. A command that could not be started is
/// reported as one that never did.
pub(super) async fn call_to_the_end(
    input: Input,
    timeout: Duration,
    ctx: ShellExecutionContext<'_>,
) -> Result<CommandRun, ShellCallError> {
    let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
    let ended = match captured_input(&input, &ctx, Some(timeout_ms)).await {
        Ok(captured) => ctx.runtime.run_to_the_end(captured).await.map_err(|error| match error {
            ManagedExecutionError::Cancelled => ShellCallError::Cancelled,
            error => ShellCallError::Runtime(error.to_string()),
        }),
        Err(error) => Err(error),
    };
    let EndedCommand { started, snapshot } = match ended {
        Ok(ended) => ended,
        Err(ShellCallError::Cancelled) => return Err(ShellCallError::Cancelled),
        Err(error) => return Ok(command_not_started(&error.to_string())),
    };
    let problem = snapshot.error_name.clone().filter(|name| name != TIMED_OUT);
    Ok(match command_result(&snapshot) {
        Some(_) if !started => command_not_started(problem.as_deref().unwrap_or("the shell could not be started")),
        Some(result) => command_run(&result, &snapshot.output_delta, problem),
        None => return Err(ShellCallError::Unavailable(unavailable())),
    })
}

/// What a captured run of `input` is started with.
async fn captured_input(
    input: &Input,
    ctx: &ShellExecutionContext<'_>,
    timeout_ms: Option<u64>,
) -> Result<StartCapturedInput, ShellCallError> {
    let authority = ctx
        .authority
        .clone()
        .ok_or_else(|| ShellCallError::Unavailable(unavailable()))?;
    let CommandExecutionAuthority::ShellAllowed { .. } = authority else {
        return Err(ShellCallError::Unavailable(unavailable()));
    };
    let command = input
        .command
        .as_deref()
        .ok_or_else(|| ShellCallError::Unavailable(unavailable()))?;
    let cwd = resolve_cwd(input.cwd.as_deref(), ctx.tool)
        .await
        .map_err(ShellCallError::Runtime)?;
    let environment = command_environment(ctx.captured_command_host, ctx.login_shell, input.profile, ctx.target_os)
        .map_err(ShellCallError::Runtime)?;
    Ok(StartCapturedInput {
        execution_id: ctx.runtime.generated_id(),
        command: command.to_owned(),
        cwd: cwd.display().to_string(),
        environment,
        authority,
        max_output_bytes: ctx.max_command_output_bytes,
        timeout_ms,
        on_output_chunk: None,
        replay_capability: ctx.replay_capability.clone(),
        artifacts: ctx.command_artifacts.clone(),
        yield_time_ms: input.yield_time_ms,
        cancel_flag: ctx.cancel_flag.clone(),
    })
}

/// Adds a notice to a run's JSON body: that startup files now run for every
/// command, which the model learns once.
fn with_notice(body: String, notice: &str) -> String {
    let Some(open) = body.strip_suffix('}') else {
        return body;
    };
    let separator = if open.trim_end().ends_with('{') { "" } else { "," };
    let notice = serde_json::Value::String(notice.to_owned());
    format!("{open}{separator}\"notice\":{notice}}}")
}

async fn call_interact(
    input: Input,
    ctx: ShellExecutionContext<'_>,
    mut terminal: Option<&mut ShellTerminalWiring<'_, '_>>,
) -> Result<ShellCallResult, ShellCallError> {
    let session_id = input
        .session_id
        .as_deref()
        .ok_or_else(|| ShellCallError::Unavailable(unavailable()))?;
    if let Some(wiring) = terminal.as_deref_mut() {
        ensure_owned_tty_indexed(&ctx, wiring, session_id).await?;
    }
    let yield_time_ms = effective_interact_yield_time(input.sends_input(), input.yield_time_ms);
    if ctx.runtime.is_tombstone(session_id) {
        if input.sends_input() {
            return Err(ShellCallError::Runtime(runtime_failure(
                &ManagedExecutionError::InvalidBackend,
            )));
        }
        if let Some(retained) = ctx
            .runtime
            .retained_terminal_snapshot(session_id)
            .map_err(map_runtime_error)?
        {
            return finish(ctx, retained, FinishAction::Command);
        }
    }
    if ctx.runtime.backend_for(session_id) == Some(Backend::Tty) {
        let wiring = terminal.ok_or_else(|| ShellCallError::Unavailable(unavailable()))?;
        return call_tty_interact(input, ctx, wiring, yield_time_ms).await;
    }
    if input.sends_input() {
        return Err(ShellCallError::Runtime(runtime_failure(
            &ManagedExecutionError::InvalidBackend,
        )));
    }
    let prepared = ctx
        .runtime
        .wait(session_id, yield_time_ms, ctx.cancel_flag.as_deref())
        .await
        .map_err(map_runtime_error)?;
    finish(ctx, prepared, FinishAction::Command)
}

async fn call_stop(
    input: Input,
    ctx: ShellExecutionContext<'_>,
    mut terminal: Option<&mut ShellTerminalWiring<'_, '_>>,
) -> Result<ShellCallResult, ShellCallError> {
    let session_id = input
        .session_id
        .as_deref()
        .ok_or_else(|| ShellCallError::Unavailable(unavailable()))?;
    if let Some(wiring) = terminal.as_deref_mut() {
        ensure_owned_tty_indexed(&ctx, wiring, session_id).await?;
    }
    if ctx.runtime.is_tombstone(session_id)
        && let Some(retained) = ctx
            .runtime
            .retained_terminal_snapshot(session_id)
            .map_err(map_runtime_error)?
    {
        return finish(ctx, retained, FinishAction::Stop);
    }
    if ctx.runtime.backend_for(session_id) == Some(Backend::Tty) {
        let wiring = terminal.ok_or_else(|| ShellCallError::Unavailable(unavailable()))?;
        if let Some(state) = ctx.runtime.state_for(session_id)
            && state != trogonai_harness_tooling::managed_execution::SnapshotState::Running
        {
            return finish_terminal_tty_stop(ctx, wiring, session_id, state).await;
        }
        refresh_tty_execution(&ctx, wiring, session_id, "").await?;
        if let Some(state) = ctx.runtime.state_for(session_id)
            && state != trogonai_harness_tooling::managed_execution::SnapshotState::Running
        {
            return finish_terminal_tty_stop(ctx, wiring, session_id, state).await;
        }
        return call_tty_stop(input, ctx, wiring).await;
    }
    let prepared = ctx
        .runtime
        .stop(session_id, input.force)
        .await
        .map_err(map_runtime_error)?;
    finish(ctx, prepared, FinishAction::Stop)
}

fn finish(
    ctx: ShellExecutionContext<'_>,
    prepared: PreparedSnapshot,
    action: FinishAction,
) -> Result<ShellCallResult, ShellCallError> {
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

fn map_runtime_error(error: ManagedExecutionError) -> ShellCallError {
    if matches!(error, ManagedExecutionError::Cancelled) {
        return ShellCallError::Cancelled;
    }
    ShellCallError::Runtime(runtime_failure(&error))
}

#[cfg(test)]
mod tests;
