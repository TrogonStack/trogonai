use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use acp_nats::AgentHandler;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, NewSessionRequest, PromptRequest, StopReason, TextContent,
};
use anyhow::{Context, Result};
use board_client::BoardClient;
use board_client::tasks::{self, HeldTask, RunTarget};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::agent_client::TaskClient;
use crate::prompt::task_prompt;

/// Pause after a failed claim or a lost lease before claiming again.
const RETRY_AFTER: Duration = Duration::from_secs(5);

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
    let key = format!("acp-worker-{}", ulid::Ulid::new().to_string().to_lowercase());
    let target = RunTarget::Ready {
        channel: settings.channel.clone(),
        labels: settings.labels.clone(),
        wait_ms: millis(settings.wait),
    };
    let lease_ms = millis(settings.lease);
    let Some((task, thread)) = tasks::claim_task(board, &settings.board, target, lease_ms, &key).await? else {
        return Ok(Turn::Idle);
    };
    if stop.is_cancelled() {
        tasks::release(board, &settings.board, &task).await?;
        return Ok(Turn::Stopped);
    }
    info!(task = %task.id, epoch = task.epoch(), "Claimed a task");
    let session = match agent.new_session(NewSessionRequest::new(settings.cwd.clone())).await {
        Ok(session) => session.session_id,
        Err(error) => {
            let reason = format!("could not open an agent session: {error}");
            return fail(board, settings, &task, reason).await;
        }
    };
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
    if answered {
        tasks::reply(board, &settings.board, &task, &text).await?;
    }
    let reason = match stop_reason {
        StopReason::EndTurn if answered => {
            tasks::complete(board, &settings.board, &task).await?;
            info!(task = %task.id, "Completed a task");
            return Ok(Turn::Completed { task: task.id });
        }
        StopReason::EndTurn => "the agent ended its turn without an answer".to_owned(),
        other => format!("the agent's turn ended with {other:?}"),
    };
    fail(board, settings, &task, reason).await
}

/// Run tasks one after another until `stop` fires. Errors from one task are
/// logged and the worker claims again after a pause.
pub async fn run(
    board: &BoardClient,
    agent: &impl AgentHandler,
    client: &TaskClient,
    settings: &WorkerSettings,
    stop: &CancellationToken,
) {
    while !stop.is_cancelled() {
        match run_one(board, agent, client, settings, stop).await {
            Ok(Turn::Stopped) => break,
            Ok(Turn::Idle | Turn::Completed { .. }) => {}
            Ok(Turn::Failed { task, reason }) => warn!(%task, %reason, "Failed a task"),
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
}

async fn fail(board: &BoardClient, settings: &WorkerSettings, task: &HeldTask, reason: String) -> Result<Turn> {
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
