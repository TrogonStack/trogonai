use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use acp_nats::AgentHandler;
use agent_client_protocol::ErrorCode;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, Implementation, InitializeRequest, InitializeResponse, LoadSessionRequest, Meta,
    NewSessionRequest, PromptRequest, PromptResponse, SessionId, StopReason, TextContent,
};
use anyhow::{Context, Result, bail};
use board_client::BoardClient;
use board_client::tasks::{self, HeldTask, RunTarget};
use board_client::trogonai::board::v1alpha1 as api;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::agent_client::{TaskClient, TurnText};
use crate::constants::{
    ACTIVE_TURN_RETRY, HOST_WAIT_BACKOFF_MAX, HOST_WAIT_BACKOFF_START, LIVE_RUN_RPC_TIMEOUT, OPERATION_ACTIVE,
    OPERATION_META, RETRY_AFTER,
};
use crate::live_probe::{self, ProbeIdentity};
use crate::prompt::task_prompt;

#[cfg(test)]
mod tests;

/// Largest future a worker entry point may put on its caller's stack (#2536).
#[cfg(test)]
pub(crate) const ENTRY_FUTURE_LIMIT: usize = 4 * 1024;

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
    agent: &(impl AgentHandler + Sync),
    client: &TaskClient,
    settings: &WorkerSettings,
    stop: &CancellationToken,
) -> Result<Turn> {
    Box::pin(run_one_inner(board, agent, client, settings, stop)).await
}

async fn run_one_inner(
    board: &BoardClient,
    agent: &(impl AgentHandler + Sync),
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

/// Clear live-run metadata without allowing cleanup to strand the worker.
/// Terminal task transitions also clear this projection, but doing it here
/// keeps the lifecycle explicit for stopped turns and future transitions.
async fn clear_live_run_best_effort(board: &BoardClient, settings: &WorkerSettings, task: &HeldTask, session: &str) {
    match tokio::time::timeout(
        LIVE_RUN_RPC_TIMEOUT,
        tasks::clear_live_run(board, &settings.board, task, session),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => warn!(task = %task.id, %error, "Could not clear live-run metadata"),
        Err(_) => warn!(task = %task.id, "Timed out clearing live-run metadata"),
    }
}

struct PermissionBinding<'a> {
    client: &'a TaskClient,
}

impl Drop for PermissionBinding<'_> {
    fn drop(&mut self) {
        self.client.end_run();
        self.client.cancel_permissions();
        self.client.clear_permission_epoch();
    }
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
    agent: &(impl AgentHandler + Sync),
    client: &TaskClient,
    settings: &WorkerSettings,
    claimed: Claimed,
    cwd: &Path,
    stop: &CancellationToken,
) -> Result<Turn> {
    Box::pin(work_inner(board, agent, client, settings, claimed, cwd, stop)).await
}

async fn work_inner(
    board: &BoardClient,
    agent: &(impl AgentHandler + Sync),
    client: &TaskClient,
    settings: &WorkerSettings,
    claimed: Claimed,
    cwd: &Path,
    stop: &CancellationToken,
) -> Result<Turn> {
    let Claimed { task, thread } = claimed;
    client.bind_permission_epoch(task.epoch());
    client.bind_permission_task(&task.id, &task.thread_id);
    let _permission_binding = PermissionBinding { client };
    if stop.is_cancelled() {
        tasks::release(board, &settings.board, &task).await?;
        return Ok(Turn::Stopped);
    }
    let body = task_prompt(&thread);
    let (session, resumed) = match open_session(agent, client, &thread, cwd, &body).await {
        Ok(opened) => opened,
        Err(error) => {
            let reason = format!("could not open an agent session: {error}");
            return fail(board, settings, &task, reason).await;
        }
    };
    if recorded_session(&thread) != Some(&*session.0) {
        tasks::record_session(board, &settings.board, &task, &session.0).await?;
    }
    info!(task = %task.id, session = %session, cwd = %cwd.display(), "Opened an agent session");
    let request = PromptRequest::new(
        session.clone(),
        vec![ContentBlock::Text(TextContent::new(body.as_str()))],
    )
    .meta(operation_meta(&task.id, &body));
    client.open(&session.0);
    let expires_at_ms = task.live_until(&thread)?;
    let prompt = prompt_when_free(agent, request);
    let updates = client.start_run(&session.0, cwd);
    let identity = ProbeIdentity {
        board: settings.board.clone(),
        task: task.id.clone(),
        epoch: task.epoch(),
        holder: task.lease.holder.clone(),
        session: session.0.to_string(),
    };
    let probes = live_probe::answer(client.live_probes(), identity, updates.clone(), agent);
    let publish = crate::live_run::publish(board, &settings.board, &task, &session.0, updates);
    let held = {
        let hold = tasks::hold(board, &settings.board, &task, expires_at_ms, prompt, stop.cancelled());
        tokio::pin!(hold);
        tokio::select! {
            result = &mut hold => result,
            // Probes are answered while the prompt runs, never after it.
            ((), ()) = Box::pin(async { tokio::join!(publish, probes) }) => hold.await,
        }
    };
    // A turn a lost claim started already wrote `resumed`; the retried
    // prompt only adds what came after, and nothing when the turn had ended.
    let text = resumed + &client.take_text(&session.0);
    let ended = match held {
        Ok(Some(ended)) => ended,
        Ok(None) => {
            cancel(agent, &session).await;
            clear_live_run_best_effort(board, settings, &task, &session.0).await;
            tasks::release(board, &settings.board, &task).await?;
            return Ok(Turn::Stopped);
        }
        Err(error) => {
            if !resumable(board, settings, &task.thread_id).await {
                cancel(agent, &session).await;
            }
            clear_live_run_best_effort(board, settings, &task, &session.0).await;
            return Err(error.context(format!("task {}", task.id)));
        }
    };
    let stop_reason = match ended {
        Ok(response) => response.stop_reason,
        Err(error) => {
            return fail(board, settings, &task, format!("the agent session failed: {error}")).await;
        }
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

/// Whether the next claim of a task whose claim was lost will resume its
/// turn: true unless Board says the task ended or was blocked. The turn is
/// then left running, since a cancel would stop the turn that claim resumes.
pub(crate) async fn resumable(board: &BoardClient, settings: &WorkerSettings, thread_id: &str) -> bool {
    match current_thread(board, &settings.board, thread_id).await {
        Ok(thread) => thread
            .task
            .as_option()
            .is_some_and(|task| matches!(task.state.as_str(), "ready" | "claimed")),
        Err(error) => {
            warn!(%thread_id, error = format!("{error:#}"), "Could not read the task after losing its claim");
            true
        }
    }
}

/// The task's thread as Board has it now.
pub(crate) async fn current_thread(board: &BoardClient, board_id: &str, thread_id: &str) -> Result<api::Thread> {
    Ok(board
        .get_thread(api::GetThreadRequest {
            board_id: board_id.into(),
            thread_id: thread_id.into(),
            ..Default::default()
        })
        .await
        .context("read the task's thread")?
        .into_owned())
}

/// Send `request`, waiting while the agent answers that another turn, such
/// as the one a lost claim left running in the same session, is still
/// active. Once that turn ends, the agent continues it or replays its end.
async fn prompt_when_free(
    agent: &impl AgentHandler,
    request: PromptRequest,
) -> agent_client_protocol::Result<PromptResponse> {
    loop {
        match agent.prompt(request.clone()).await {
            Err(error) if i32::from(error.code) == OPERATION_ACTIVE => {
                tokio::time::sleep(ACTIVE_TURN_RETRY).await;
            }
            ended => return ended,
        }
    }
}

/// The session the task's last lost claim ran in, if Board recorded one.
fn recorded_session(thread: &api::Thread) -> Option<&str> {
    thread.task.as_option().and_then(|task| task.session.as_deref())
}

/// Load the session a lost claim of this task ran in, so the agent can
/// finish that turn rather than start the task over, or open a new one.
///
/// Also returns the answer the loaded session's history holds so far for
/// this same prompt: the agent text a lost claim's turn wrote before it was
/// cut off, or all of it when the turn had ended. The load replays the
/// history as session updates, which the bridge hands to `client` before the
/// load is answered.
async fn open_session(
    agent: &(impl AgentHandler + Sync),
    client: &TaskClient,
    thread: &api::Thread,
    cwd: &Path,
    prompt: &str,
) -> agent_client_protocol::Result<(SessionId, String)> {
    if let Some(recorded) = recorded_session(thread) {
        client.open(recorded);
        let loaded = agent
            .load_session(LoadSessionRequest::new(recorded.to_owned(), cwd))
            .await;
        let replayed = client.take_turn(recorded);
        match loaded {
            Ok(_) => return Ok((SessionId::new(recorded), resumed_answer(replayed, prompt))),
            Err(error) => {
                warn!(session = recorded, %error, "Could not load the task's agent session; opening a new one")
            }
        }
    }
    let session = agent.new_session(NewSessionRequest::new(cwd)).await?.session_id;
    Ok((session, String::new()))
}

/// The agent's text in a replayed history's last turn when that turn
/// answers `prompt`; a turn for another prompt is not this task's answer.
pub(crate) fn resumed_answer(replayed: TurnText, prompt: &str) -> String {
    if replayed.user.trim() == prompt.trim() {
        replayed.agent
    } else {
        String::new()
    }
}

/// The prompt's operation id, the same for every claim that sends the same
/// prompt for the task, so an agent that journals turns continues a cut-off
/// turn instead of running its tool calls again.
fn operation_meta(task_id: &str, prompt: &str) -> Meta {
    let digest = Sha256::new()
        .chain_update(task_id)
        // A separator, so no two (task, prompt) pairs hash the same bytes.
        .chain_update([0])
        .chain_update(prompt)
        .finalize();
    let id = format!("board-task-{}", hex::encode(&digest[..16]));
    let mut meta = Meta::new();
    let entry = serde_json::Map::from_iter([("operationId".to_owned(), serde_json::Value::String(id))]);
    meta.insert(OPERATION_META.to_owned(), serde_json::Value::Object(entry));
    meta
}

/// Run tasks one after another until `stop` fires. Errors from one task are
/// logged and the worker claims again after a pause. An error means the
/// worker cannot go on (see [`ClientEndedError`]).
pub async fn run(
    board: &BoardClient,
    agent: &(impl AgentHandler + Sync),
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
