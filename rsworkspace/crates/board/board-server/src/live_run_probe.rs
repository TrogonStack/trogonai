//! Verifies, before the inspector offers a task's terminal, that the worker
//! process running the task answers now and holds the run Board recorded.
//!
//! The recorded live run and lease only show what a worker last wrote; a
//! crashed worker leaves both in place until the lease expires. This probe
//! asks the process itself over NATS (see [`board_client::live_probe`]) and
//! fails closed: no answer, a stale or mismatched answer, or answers from
//! more than one process all leave the terminal unoffered.

mod constants;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use board_client::live_probe::{ProbeReply, ProbeRequest, probe_subject};
use board_client::trogonai::board::v1alpha1 as api;
use connectrpc::RequestContext;
use futures_util::StreamExt;
use http::{HeaderMap, header::CACHE_CONTROL};
use serde::Serialize;

use crate::{Gateway, rpc::service_error, wire_error::failure};
use constants::{MAX_REPLIES, PROBE_TIMEOUT, SECOND_REPLY_WINDOW};

/// The run Board recorded, which a probe reply must match exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedRun {
    pub(crate) board: String,
    pub(crate) task: String,
    pub(crate) epoch: u64,
    pub(crate) holder: String,
    pub(crate) session: String,
    pub(crate) machine: String,
    pub(crate) agent: String,
    pub(crate) terminal: String,
}

impl RecordedRun {
    /// The run to verify, or none unless the task is claimed under an
    /// unexpired lease with a running live run and a recorded session.
    pub(crate) fn of(board: &str, task_id: &str, task: &api::Task, now_ms: u64) -> Option<Self> {
        let lease = task.lease.as_option()?;
        let live_run = task.live_run.as_option()?;
        let session = task.session.as_deref().filter(|session| !session.is_empty())?;
        (task.state == "claimed" && lease.expires_at_ms > now_ms && live_run.liveness == "running").then(|| Self {
            board: board.to_owned(),
            task: task_id.to_owned(),
            epoch: lease.epoch,
            holder: lease.holder.clone(),
            session: session.to_owned(),
            machine: live_run.machine.clone(),
            agent: live_run.agent.clone(),
            terminal: live_run.terminal.clone(),
        })
    }

    fn matches(&self, nonce: &str, reply: &ProbeReply) -> bool {
        reply.nonce == nonce
            && reply.board == self.board
            && reply.task == self.task
            && reply.epoch == self.epoch
            && reply.holder == self.holder
            && reply.session == self.session
            && reply.machine == self.machine
            && reply.agent == self.agent
            && reply.terminal == self.terminal
            && !reply.instance.is_empty()
    }
}

/// Why a run was not verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Refusal {
    /// Board's record shows no running live run under a live claim.
    NotRunning,
    /// No worker process answered in time, or NATS was unreachable.
    Unavailable,
    /// The process answered for another claim, session or terminal.
    Mismatch,
    /// More than one process answered for the run.
    Conflict,
}

/// What the inspector reads. Only `verified: true` may offer a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(crate) enum Outcome {
    #[serde(rename_all = "camelCase")]
    Verified {
        verified: bool,
        epoch: String,
        session: String,
        terminal: String,
        instance: String,
        checked_at_ms: String,
    },
    Refused {
        verified: bool,
        reason: Refusal,
    },
}

impl Outcome {
    fn refused(reason: Refusal) -> Self {
        Self::Refused {
            verified: false,
            reason,
        }
    }
}

/// Judge the replies one probe collected. Any unreadable or mismatched
/// reply, or replies from two processes, refuses the run.
pub(crate) fn judge(recorded: &RecordedRun, nonce: &str, replies: &[Option<ProbeReply>], now_ms: u64) -> Outcome {
    let mut matched = Vec::with_capacity(replies.len());
    for reply in replies {
        match reply {
            Some(reply) if recorded.matches(nonce, reply) => matched.push(reply),
            _ => return Outcome::refused(Refusal::Mismatch),
        }
    }
    let Some(reply) = matched.first().copied() else {
        return Outcome::refused(Refusal::Unavailable);
    };
    if matched.iter().any(|other| other.instance != reply.instance) {
        return Outcome::refused(Refusal::Conflict);
    }
    Outcome::Verified {
        verified: true,
        epoch: reply.epoch.to_string(),
        session: reply.session.clone(),
        terminal: reply.terminal.clone(),
        instance: reply.instance.clone(),
        checked_at_ms: now_ms.to_string(),
    }
}

/// Publish `request` and collect replies: the first within `timeout`, then
/// any others within `window`. Subscribing, publishing and flushing count
/// against `timeout` too, so the whole ask ends within `timeout + window`.
/// `None` is a reply that could not be read.
pub(crate) async fn ask(
    nats: &async_nats::Client,
    subject: String,
    request: &ProbeRequest,
    timeout: Duration,
    window: Duration,
) -> anyhow::Result<Vec<Option<ProbeReply>>> {
    let first_by = tokio::time::Instant::now() + timeout;
    let payload = serde_json::to_vec(request)?;
    let inbox = nats.new_inbox();
    let sent = tokio::time::timeout_at(first_by, async {
        let replies = nats.subscribe(inbox.clone()).await?;
        nats.publish_with_reply(subject, inbox, payload.into()).await?;
        nats.flush().await?;
        anyhow::Ok(replies)
    });
    let Ok(sent) = sent.await else {
        return Ok(Vec::new());
    };
    let mut replies = sent?;
    let mut collected = Vec::new();
    let mut deadline = first_by;
    while collected.len() < MAX_REPLIES {
        let Ok(Some(message)) = tokio::time::timeout_at(deadline, replies.next()).await else {
            break;
        };
        if message.status == Some(async_nats::StatusCode::NO_RESPONDERS) {
            break;
        }
        if collected.is_empty() {
            deadline = tokio::time::Instant::now() + window;
        }
        collected.push(serde_json::from_slice(&message.payload).ok());
    }
    Ok(collected)
}

/// Judge the replies against the run Board records once they are in. The
/// run must still be recorded, under a lease that has not expired, exactly
/// as it was when the probe went out; a renewal that only moves the lease's
/// expiry is the same run.
pub(crate) fn settle(
    before: &RecordedRun,
    after: Option<&RecordedRun>,
    nonce: &str,
    replies: &[Option<ProbeReply>],
    now_ms: u64,
) -> Outcome {
    match after {
        None => Outcome::refused(Refusal::NotRunning),
        Some(after) if after != before => Outcome::refused(Refusal::Mismatch),
        Some(after) => judge(after, nonce, replies, now_ms),
    }
}

fn nonce() -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| anyhow::anyhow!("probe nonce: {error}"))?;
    Ok(hex::encode(bytes))
}

fn now_ms() -> anyhow::Result<u64> {
    let elapsed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    Ok(u64::try_from(elapsed.as_millis())?)
}

/// The run Board records for `thread` now, if it is one to probe.
async fn recorded(
    gateway: &Gateway,
    board: &str,
    caller: &board_runtime::access::Caller,
    thread: &str,
) -> Result<Option<RecordedRun>, Response> {
    let state = gateway
        .store
        .read_thread(board, caller, thread)
        .await
        .map_err(|error| failure(service_error(error)))?;
    let now = now_ms().map_err(|error| failure(service_error(error)))?;
    Ok(state
        .task()
        .map(|task| crate::rpc::task_out(thread, task))
        .transpose()
        .map_err(failure)?
        .and_then(|task| RecordedRun::of(board, &task.id, &task, now)))
}

async fn verify(gateway: &Gateway, board: &str, thread: &str, headers: HeaderMap) -> Result<Outcome, Response> {
    let caller = gateway
        .caller(&RequestContext::new(headers), board)
        .await
        .map_err(failure)?;
    let thread = Box::pin(gateway.store.resolve_thread_id(board, &caller.access, thread))
        .await
        .map_err(|error| failure(service_error(error)))?;
    let Some(before) = recorded(gateway, board, &caller, &thread).await? else {
        return Ok(Outcome::refused(Refusal::NotRunning));
    };
    let nonce = nonce().map_err(|error| failure(service_error(error)))?;
    let request = ProbeRequest {
        nonce: nonce.clone(),
        board: board.to_owned(),
        task: before.task.clone(),
    };
    let subject = probe_subject(board, &before.task);
    let replies = match ask(
        &gateway.store.nats_client(),
        subject,
        &request,
        PROBE_TIMEOUT,
        SECOND_REPLY_WINDOW,
    )
    .await
    {
        Ok(replies) => replies,
        Err(error) => {
            tracing::warn!(%error, "Could not probe a task's worker");
            return Ok(Outcome::refused(Refusal::Unavailable));
        }
    };
    let after = recorded(gateway, board, &caller, &thread).await?;
    let now = now_ms().map_err(|error| failure(service_error(error)))?;
    Ok(settle(&before, after.as_ref(), &nonce, &replies, now))
}

/// `GET /v1alpha1/boards/{board}/threads/{thread}/live-run`: probe the task's
/// worker now. Readers of the thread may ask; the answer never carries more
/// than the thread's recorded live run already shows, plus an opaque
/// process identity.
pub(crate) async fn read(
    State(gateway): State<Arc<Gateway>>,
    Path((board, thread)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let gateway = match gateway.for_board(&board).await {
        Ok(scoped) => scoped,
        Err(error) => return failure(error),
    };
    match verify(&gateway, &board, &thread, headers).await {
        Ok(outcome) => ([(CACHE_CONTROL, "private, no-store")], Json(outcome)).into_response(),
        Err(response) => response,
    }
}
