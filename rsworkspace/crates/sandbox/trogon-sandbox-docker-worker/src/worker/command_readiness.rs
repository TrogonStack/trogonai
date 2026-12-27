//! Serves the public `command_readiness` RPC for this worker's own assignments.
//!
//! The probe's subject names the exact worker and lease, so this worker subscribes to its own filter alone and
//! answers only what it can verify: a signed request for exactly this worker, for a lease it holds. A refused
//! or unverified request still gets a typed `denied` reply, so a probe never waits out its timeout on a worker
//! that cannot admit it.

use std::sync::Arc;

use async_nats::Client;
use futures::StreamExt;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{CommandReadinessDeniedReason, CommandReadinessResponse, ProviderKind, WorkerId};
use trogon_sandbox_protocol::{global_verifier, subjects};

use crate::adapter::DockerWorkerProvider;

use super::constants::MAX_READINESS_REPLY_BYTES;

/// Subscribes to this worker's `command_readiness` subjects and answers them until `cancel` fires. The
/// subscription is established before the call returns, so it is in place before the worker reports ready.
/// Each probe is answered in its own task: a probe can hold its container for its whole bounded window, and
/// one slow or unhealthy container must not delay the answers other leases are waiting on.
pub(super) async fn serve(
    client: &Client,
    provider: Arc<DockerWorkerProvider>,
    worker: WorkerId,
    cancel: &CancellationToken,
) -> anyhow::Result<()> {
    let mut readiness = client
        .subscribe(subjects::worker_command_readiness_filter(
            ProviderKind::LocalDocker,
            &worker,
        ))
        .await?;
    let client = client.clone();
    let cancel = cancel.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                message = readiness.next() => {
                    let Some(message) = message else { break };
                    let answer = answer(client.clone(), Arc::clone(&provider), worker.clone(), message);
                    tokio::spawn(answer);
                }
            }
        }
    });
    Ok(())
}

async fn answer(client: Client, provider: Arc<DockerWorkerProvider>, worker: WorkerId, message: async_nats::Message) {
    let Some(reply) = message.reply.clone() else {
        return;
    };
    let response = match global_verifier().admit_message_scope(
        message.subject.as_str(),
        message.headers.as_ref(),
        &message.payload,
    ) {
        Ok(scope) => {
            provider
                .answer_command_readiness(&worker, message.subject.as_str(), &message.payload, scope.as_ref())
                .await
        }
        Err(_) => CommandReadinessResponse::Denied {
            reason: CommandReadinessDeniedReason::InvalidRequest,
        },
    };
    let Ok(body) = serde_json::to_vec(&response) else {
        return;
    };
    if body.len() > MAX_READINESS_REPLY_BYTES {
        return;
    }
    if let Err(error) = client.publish(reply, body.into()).await {
        tracing::warn!(%error, "failed to publish a command-readiness answer");
    }
}
