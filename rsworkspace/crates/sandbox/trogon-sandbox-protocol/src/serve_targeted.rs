use std::error::Error;
use std::sync::Arc;

use async_nats::{Client, Message, SubscribeError};
use futures::StreamExt;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderDispatchPayload, ProviderDispatchReply, WorkerId};

use crate::{
    TargetedHost, VerifiedRequest, cleanup_authority, decode_verified, nats_transfer, publish_json, refused_cleanup,
    subjects, subscribe_verified, subscribe_verified_context, targeted_failure_reply,
};

/// Serves the assignments addressed to this worker alone until `cancel` fires: dispatches on its intake subject and
/// cleanups on its cleanup subject. A host with no dispatch ledger takes no assignments. Returns once both subjects
/// are subscribed, so a caller can announce the worker as targeted only after this.
pub async fn serve_targeted<H: TargetedHost>(
    client: &Client,
    host: H,
    cancel: &CancellationToken,
) -> Result<(), SubscribeError> {
    let Some(ledger) = host.dispatch_ledger() else {
        return Ok(());
    };
    let worker_id = ledger.worker_id().clone();
    let mut dispatches = subscribe_verified(client, subjects::worker_dispatch(H::PROVIDER, &worker_id)).await?;
    let mut cleanups = subscribe_verified_context(client, subjects::worker_cleanup(H::PROVIDER, &worker_id)).await?;
    let (client, host, cancel) = (client.clone(), Arc::new(host), cancel.clone());
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                next = dispatches.next() => {
                    let Some(message) = next else { break };
                    tokio::spawn(answer_dispatch(client.clone(), Arc::clone(&host), worker_id.clone(), message));
                }
                next = cleanups.next() => {
                    let Some(verified) = next else { break };
                    tokio::spawn(answer_cleanup(client.clone(), Arc::clone(&host), verified));
                }
            }
        }
    });
    Ok(())
}

/// Answers one dispatch: a payload that cannot be received is unavailable, one that cannot be verified for this
/// worker is rejected, and any other is leased by the host, which replies with the lease or the reason it could not
/// grant one (see [`targeted_failure_reply`]).
async fn answer_dispatch<H: TargetedHost>(client: Client, host: Arc<H>, worker_id: WorkerId, message: Message) {
    let reply = match nats_transfer::receive(&client, &message).await {
        Err(error) => ProviderDispatchReply::Unavailable {
            unavailable: error.to_string(),
        },
        Ok(bytes) => match decode_verified::<ProviderDispatchPayload>(&bytes, Some(&worker_id)) {
            Err(error) => ProviderDispatchReply::DispatchRejected {
                decode_error: error.to_string(),
            },
            Ok(payload) => match host.dispatch(payload).await {
                Ok(lease) => ProviderDispatchReply::Granted(lease),
                Err(error) => targeted_failure_reply(&error),
            },
        },
    };
    if let Some(subject) = message.reply {
        publish_json(&client, subject, &reply, "targeted dispatch").await;
    }
}

/// Answers one cleanup. A cleanup destroys what the assignment's receipt names, even after a restart lost the worker's
/// own record of it, so it runs only for a request signed for exactly the lease, worker, attempt and epoch it names;
/// any other gets a failure.
async fn answer_cleanup<H: TargetedHost>(client: Client, host: Arc<H>, verified: VerifiedRequest) {
    let VerifiedRequest { message, scope } = verified;
    let Some(reply) = message.reply.clone() else {
        return;
    };
    let received = async {
        let bytes = nats_transfer::receive(&client, &message).await?;
        let request: ProviderCleanupRequest = serde_json::from_slice(&bytes)?;
        Ok::<_, Box<dyn Error + Send + Sync>>((bytes, request))
    }
    .await;
    let Ok((bytes, request)) = received.inspect_err(|error| warn!(%error, "failed to read a targeted cleanup")) else {
        return;
    };
    let response = match cleanup_authority(scope, message.subject.as_str(), &bytes, &request) {
        Some(scope) => host.cleanup(&request, &scope.tenant).await,
        None => refused_cleanup(&request),
    };
    publish_json(&client, reply, &response, "targeted cleanup").await;
}
