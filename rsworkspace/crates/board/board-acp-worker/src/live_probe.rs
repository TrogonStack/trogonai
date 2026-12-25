//! Answers Board's live-run probes for the task this process runs, so Board
//! offers the task's terminal only while this process holds the run and its
//! agent still reports the run's session open.

use std::sync::OnceLock;

use acp_nats::AgentHandler;
use agent_client_protocol::v1::schema::{SessionStatus, SessionStatusRequest, SessionStatusResponse};
use board_client::live_probe::{ProbeReply, ProbeRequest, probe_subject};
use board_client::trogonai::board::v1alpha1::TaskLiveRun;
use futures_util::StreamExt;
use tokio::sync::watch;
use tracing::{debug, warn};

use crate::constants::PROBE_STATUS_TIMEOUT;

#[cfg(test)]
mod tests;

/// The claim and session a probe reply reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProbeIdentity {
    pub(crate) board: String,
    pub(crate) task: String,
    pub(crate) epoch: u64,
    pub(crate) holder: String,
    pub(crate) session: String,
}

/// This process's identity in probe replies. A restarted worker has a new one.
pub(crate) fn instance() -> &'static str {
    static INSTANCE: OnceLock<String> = OnceLock::new();
    INSTANCE.get_or_init(|| ulid::Ulid::generate().to_string().to_lowercase())
}

/// Answer probes for `identity` over `nats` until the subscription ends.
///
/// Each probe asks `agent` for the session's status first, and gets a reply
/// only when the agent answers `open` within [`PROBE_STATUS_TIMEOUT`]. A
/// saved, unknown or failed status, or none in time, leaves the probe
/// unanswered, which Board reads as unavailable. Without `nats` this never
/// answers and never ends.
pub(crate) async fn answer(
    nats: Option<async_nats::Client>,
    identity: ProbeIdentity,
    run: watch::Receiver<TaskLiveRun>,
    agent: &(impl AgentHandler + Sync),
) {
    let Some(nats) = nats else {
        return std::future::pending().await;
    };
    let mut probes = match nats.subscribe(probe_subject(&identity.board, &identity.task)).await {
        Ok(probes) => probes,
        Err(error) => {
            warn!(task = %identity.task, %error, "Could not answer live-run probes");
            return std::future::pending().await;
        }
    };
    while let Some(message) = probes.next().await {
        let Some(reply_to) = message.reply else { continue };
        let Some(request) = accept(&identity, &message.payload) else {
            continue;
        };
        let status = tokio::time::timeout(
            PROBE_STATUS_TIMEOUT,
            agent.session_status(SessionStatusRequest::new(identity.session.clone())),
        )
        .await
        .ok();
        if !is_open(status.as_ref()) {
            debug!(task = %identity.task, "Left a live-run probe unanswered: the session is not open");
            continue;
        }
        let reply = reply(&identity, request, &run.borrow());
        let Ok(payload) = serde_json::to_vec(&reply) else {
            continue;
        };
        if let Err(error) = nats.publish(reply_to, payload.into()).await {
            warn!(task = %identity.task, %error, "Could not answer a live-run probe");
        }
    }
}

/// The probe in `payload`, when it asks about this run.
pub(crate) fn accept(identity: &ProbeIdentity, payload: &[u8]) -> Option<ProbeRequest> {
    let request: ProbeRequest = serde_json::from_slice(payload).ok()?;
    (request.board == identity.board && request.task == identity.task && !request.nonce.is_empty()).then_some(request)
}

/// Whether the agent's answer to `session/status`, `None` when it gave none
/// in time, shows the session open. Anything else fails closed.
pub(crate) fn is_open(status: Option<&agent_client_protocol::Result<SessionStatusResponse>>) -> bool {
    matches!(status, Some(Ok(response)) if response.status == SessionStatus::Open)
}

/// The reply to `request` for this run, with the latest snapshot in `run`.
pub(crate) fn reply(identity: &ProbeIdentity, request: ProbeRequest, run: &TaskLiveRun) -> ProbeReply {
    ProbeReply {
        nonce: request.nonce,
        board: request.board,
        task: request.task,
        epoch: identity.epoch,
        holder: identity.holder.clone(),
        session: identity.session.clone(),
        machine: run.machine.clone(),
        agent: run.agent.clone(),
        terminal: run.terminal.clone(),
        instance: instance().to_owned(),
    }
}
