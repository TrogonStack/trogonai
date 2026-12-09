//! Running one decoded `shell` call through the managed execution runtime.

use trogonai_harness_tooling::command_admission::CommandExecutionAuthority;
use trogonai_harness_tooling::managed_execution::{ManagedExecutionError, PreparedSnapshot, StartCapturedInput};
use trogonai_harness_tooling::managed_execution_contract::Backend;
use trogonai_harness_tooling::shell_snapshot::{self, DirtyReason, ShellSnapshots, StartupNotice};

use super::arguments::{effective_interact_yield_time, run_yield_time};
use super::call_types::{ShellCallError, ShellCallResult, ShellExecutionContext};
use super::delivery::{FinishAction, finish_prepared};
use super::errors::{runtime_failure, unavailable};
use super::evidence::ShellEvidence;
use super::input::{Action, Input};
use super::resolution::{command_environment, resolve_cwd};
use super::tty::{
    ShellTerminalWiring, call_tty_interact, call_tty_run, call_tty_stop, ensure_owned_tty_indexed,
    finish_terminal_tty_stop, refresh_tty_execution,
};

mod constants;
use constants::SHORTENED_RUN_NOTICE;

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

/// Runs a command for at most the run's own wait, and says so when the call
/// asked to wait longer and the command is still running.
async fn call_run(
    mut input: Input,
    ctx: ShellExecutionContext<'_>,
    terminal: Option<&mut ShellTerminalWiring<'_, '_>>,
) -> Result<ShellCallResult, ShellCallError> {
    let asked_ms = input.yield_time_ms;
    input.yield_time_ms = run_yield_time(asked_ms);
    let shortened = asked_ms > input.yield_time_ms;
    let (mut result, startup_notice) = if input.tty {
        let wiring = terminal.ok_or_else(|| ShellCallError::Unavailable(unavailable()))?;
        (call_tty_run(input, ctx, wiring).await?, None)
    } else {
        call_captured_run(input, ctx).await?
    };
    let shortened = shortened && ShellEvidence::parse(&result.body).is_some_and(|evidence| evidence.is_running());
    let notice = [
        startup_notice.as_ref().map(StartupNotice::as_str),
        shortened.then_some(SHORTENED_RUN_NOTICE),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    if !notice.is_empty() {
        result.body = with_notice(result.body, &notice);
    }
    Ok(result)
}

/// Runs a command without a terminal, with the startup-files fallback notice
/// when this run is the first to learn of it.
async fn call_captured_run(
    input: Input,
    ctx: ShellExecutionContext<'_>,
) -> Result<(ShellCallResult, Option<StartupNotice>), ShellCallError> {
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
    if input.reload
        && let Some(owner) = shell_snapshot::installed()
    {
        owner.mark_dirty(DirtyReason::AgentReload);
    }
    let cwd = resolve_cwd(input.cwd.as_deref(), ctx.tool)
        .await
        .map_err(ShellCallError::Runtime)?;
    let environment = command_environment(ctx.captured_command_host, ctx.login_shell, input.profile, ctx.target_os)
        .map_err(ShellCallError::Runtime)?;
    let execution_id = ctx.runtime.generated_id();
    let timeout_ms = match input.timeout_ms {
        Some(value) => Some(value),
        None => ctx.command_timeout_ms,
    };
    let prepared = ctx
        .runtime
        .start_captured(StartCapturedInput {
            execution_id,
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
        .await
        .map_err(map_runtime_error)?;
    let result = finish(ctx, prepared, FinishAction::Command)?;
    let notice = shell_snapshot::installed().and_then(ShellSnapshots::take_result_notice);
    Ok((result, notice))
}

/// Adds a notice to a run's JSON body: that startup files now run for every
/// command, which the model learns once, or that the run's wait was cut.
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
    let yield_time_ms = effective_interact_yield_time(
        input.chars.as_deref().is_some_and(|text| !text.is_empty()),
        input.yield_time_ms,
    );
    if ctx.runtime.is_tombstone(session_id) {
        if input.chars.as_deref().is_some_and(|text| !text.is_empty()) {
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
    if input.chars.as_deref().is_some_and(|text| !text.is_empty()) {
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
