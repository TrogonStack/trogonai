use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use acp_nats::AgentHandler;
use agent_client_protocol::ErrorCode;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, Implementation, InitializeRequest, InitializeResponse, NewSessionRequest,
    PromptRequest, StopReason, TextContent,
};
use anyhow::{Context, Result, bail};
use board_client::BoardClient;
use board_client::tasks::{self, HeldTask, RunTarget};
use board_client::trogonai::board::v1 as api;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::agent_client::TaskClient;
use crate::constants::{HOST_WAIT_BACKOFF_MAX, HOST_WAIT_BACKOFF_START, RETRY_AFTER};
use crate::prompt::task_prompt;

#[cfg(test)]
mod tests;

/// The ACP client of a task's sandbox ended mid-turn. The worker stops on it.
#[derive(Debug, thiserror::Error)]
#[error("the task's ACP client ended ({0}); agent updates can no longer be received")]
pub struct ClientEndedError(pub(crate) String);

/// Which tasks the worker takes and how it holds them.
#[derive(Debug, Clone)]
pub struct WorkerSettings {
    pub board: String,
    pub channel: String,
    pub labels: BTreeMap<String, String>,
    /// How long each claim lasts; the worker renews it every third of this.
    pub lease: Duration,
    /// How long one `ClaimNext` waits for a ready task.
    pub wait: Duration,
    /// The directory the agent works in.
    pub cwd: PathBuf,
}

/// The `initialize` the worker sends its agent.
pub fn initialize_request() -> InitializeRequest {
    InitializeRequest::new(ProtocolVersion::V1)
        .client_info(Implementation::new("board-acp-worker", env!("CARGO_PKG_VERSION")))
}

/// Initialize the agent `acp-host` serves, waiting up to `wait` for a host
/// that is not serving yet. Nothing answering the prefix, which acp-nats
/// reports as [`acp_nats::AGENT_UNAVAILABLE`], is asked again with a backoff;
/// any other answer is the agent's, and final. `None` when `stop` fires first.
pub async fn initialize_when_served(
    agent: &impl AgentHandler,
    wait: Duration,
    stop: &CancellationToken,
) -> Result<Option<InitializeResponse>> {
    retry_initialize(wait, stop, HOST_WAIT_BACKOFF_START, || {
        agent.initialize(initialize_request())
    })
    .await
}

pub(crate) async fn retry_initialize<F, Fut>(
    wait: Duration,
    stop: &CancellationToken,
    first_backoff: Duration,
    mut attempt: F,
) -> Result<Option<InitializeResponse>>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = agent_client_protocol::Result<InitializeResponse>>,
{
    let deadline = tokio::time::Instant::now() + wait;
    let mut backoff = first_backoff;
    loop {
        let result = tokio::select! {
            () = stop.cancelled() => return Ok(None),
            result = attempt() => result,
        };
        match result {
            Ok(initialized) => return Ok(Some(initialized)),
            Err(error) if error.code == ErrorCode::new(acp_nats::AGENT_UNAVAILABLE) => {
                if tokio::time::Instant::now() + backoff > deadline {
                    bail!("no acp-host served this prefix within {wait:?}: {error}");
                }
                warn!(%error, retry_in = ?backoff, "acp-host is not serving yet; waiting for it");
                tokio::select! {
                    () = stop.cancelled() => return Ok(None),
                    () = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(HOST_WAIT_BACKOFF_MAX);
            }
            Err(error) => return Err(anyhow::Error::new(error).context("initialize the agent")),
        }
    }
}

/// What one pass of [`run_one`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Turn {
    /// No task became ready within the wait.
    Idle,
    /// The agent ended its turn; its answer was posted and the task completed.
    Completed { task: String },
    /// The task was failed with this reason.
    Failed { task: String, reason: String },
    /// `stop` fired; the task, if one was claimed, was released.
    Stopped,
}

/// Claim one ready task and run it as an agent session. An error means the
/// claim was lost or Board could not be reached; the task then needs nothing
/// more from this worker, since its lease will expire.
pub async fn run_one(
    board: &BoardClient,
    agent: &impl AgentHandler,
    client: &TaskClient,
    settings: &WorkerSettings,
    stop: &CancellationToken,
) -> Result<Turn> {
    let Some((task, thread)) = claim(board, settings).await? else {
        return Ok(Turn::Idle);
    };
    work(
        board,
        agent,
        client,
        settings,
        Claimed { task, thread },
        &settings.cwd,
        stop,
    )
    .await
}

/// A task this worker holds the claim for, with its thread as claimed.
pub(crate) struct Claimed {
    pub(crate) task: HeldTask,
    pub(crate) thread: api::Thread,
}

/// Wait up to `settings.wait` for a ready task and claim it.
pub(crate) async fn claim(board: &BoardClient, settings: &WorkerSettings) -> Result<Option<(HeldTask, api::Thread)>> {
    let key = format!("acp-worker-{}", ulid::Ulid::generate().to_string().to_lowercase());
    let target = RunTarget::Ready {
        channel: settings.channel.clone(),
        labels: settings.labels.clone(),
        wait_ms: millis(settings.wait),
    };
    let claimed = tasks::claim_task(board, &settings.board, target, millis(settings.lease), &key).await?;
    if let Some((task, _)) = &claimed {
        info!(task = %task.id, epoch = task.epoch(), "Claimed a task");
    }
    Ok(claimed)
}

/// Run a claimed task as an agent session opened in `cwd`, as the agent sees
/// that path, and settle the claim: complete, fail or release it.
pub(crate) async fn work(
    board: &BoardClient,
    agent: &impl AgentHandler,
    client: &TaskClient,
    settings: &WorkerSettings,
    claimed: Claimed,
    cwd: &Path,
    stop: &CancellationToken,
) -> Result<Turn> {
    let Claimed { task, thread } = claimed;
    if stop.is_cancelled() {
        tasks::release(board, &settings.board, &task).await?;
        return Ok(Turn::Stopped);
    }
    let session = match agent.new_session(NewSessionRequest::new(cwd)).await {
        Ok(session) => session.session_id,
        Err(error) => {
            let reason = format!("could not open an agent session: {error}");
            return fail(board, settings, &task, reason).await;
        }
    };
    info!(task = %task.id, session = %session, cwd = %cwd.display(), "Opened an agent session");
    let request = PromptRequest::new(
        session.clone(),
        vec![ContentBlock::Text(TextContent::new(task_prompt(&thread)))],
    );
    client.open(&session.0);
    let expires_at_ms = task.live_until(&thread)?;
    let prompt = agent.prompt(request);
    let held = tasks::hold(board, &settings.board, &task, expires_at_ms, prompt, stop.cancelled()).await;
    let text = client.take_text(&session.0);
    let ended = match held {
        Ok(Some(ended)) => ended,
        Ok(None) => {
            cancel(agent, &session).await;
            tasks::release(board, &settings.board, &task).await?;
            return Ok(Turn::Stopped);
        }
        Err(error) => {
            cancel(agent, &session).await;
            return Err(error.context(format!("task {}", task.id)));
        }
    };
    let stop_reason = match ended {
        Ok(response) => response.stop_reason,
        Err(error) => return fail(board, settings, &task, format!("the agent session failed: {error}")).await,
    };
    let answered = !text.trim().is_empty();
    let reason = match stop_reason {
        StopReason::EndTurn if answered => {
            tasks::complete_with_reply(board, &settings.board, &task, &text).await?;
            info!(task = %task.id, "Completed a task");
            return Ok(Turn::Completed { task: task.id });
        }
        StopReason::EndTurn => "the agent ended its turn without an answer".to_owned(),
        other => format!("the agent's turn ended with {other:?}"),
    };
    if answered {
        tasks::reply(board, &settings.board, &task, &text).await?;
    }
    fail(board, settings, &task, reason).await
}

/// Run tasks one after another until `stop` fires. Errors from one task are
/// logged and the worker claims again after a pause. An error means the
/// worker cannot go on (see [`ClientEndedError`]).
pub async fn run(
    board: &BoardClient,
    agent: &impl AgentHandler,
    client: &TaskClient,
    settings: &WorkerSettings,
    stop: &CancellationToken,
) -> Result<()> {
    run_passes(stop, || run_one(board, agent, client, settings, stop)).await
}

/// Call `pass` until `stop` fires or a pass reports [`Turn::Stopped`]. A
/// failed pass is logged and the next one starts after a pause, except a
/// [`ClientEndedError`], which ends the loop with that error.
pub(crate) async fn run_passes<F, Fut>(stop: &CancellationToken, mut pass: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Turn>>,
{
    while !stop.is_cancelled() {
        match pass().await {
            Ok(Turn::Stopped) => break,
            Ok(Turn::Idle | Turn::Completed { .. }) => {}
            Ok(Turn::Failed { task, reason }) => warn!(%task, %reason, "Failed a task"),
            Err(error) if error.is::<ClientEndedError>() => return Err(error),
            Err(error) => {
                warn!(
                    error = format!("{error:#}"),
                    "Worker pass failed; claiming again after a pause"
                );
                tokio::select! {
                    () = stop.cancelled() => break,
                    () = tokio::time::sleep(RETRY_AFTER) => {}
                }
            }
        }
    }
    Ok(())
}

pub(crate) async fn fail(
    board: &BoardClient,
    settings: &WorkerSettings,
    task: &HeldTask,
    reason: String,
) -> Result<Turn> {
    tasks::fail(board, &settings.board, task, reason.clone())
        .await
        .context("fail the task")?;
    Ok(Turn::Failed {
        task: task.id.clone(),
        reason,
    })
}

/// Ask the agent to stop a turn the worker no longer holds a claim for.
async fn cancel(agent: &impl AgentHandler, session: &agent_client_protocol::v1::schema::SessionId) {
    if let Err(error) = agent.cancel(CancelNotification::new(session.clone())).await {
        warn!(session = %session, %error, "Could not cancel the agent's turn");
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
