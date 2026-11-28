use std::sync::Arc;

use async_nats::Client;
use futures::StreamExt;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use trogon_sandbox_contract::{
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderDispatchReply, ProviderKind,
    WorkerId,
};
use trogon_sandbox_protocol::{
    INVALID_CLEANUP_SCOPE, VerifiedRequest, decode_verified, nats_transfer, subjects, subscribe_verified,
    subscribe_verified_context,
};

use crate::publish_reply::publish_reply;
use crate::{AcaWorkerProvider, WorkerError};

/// Serves the assignments addressed to this worker alone: dispatches on its intake subject and cleanups on its cleanup
/// subject. A worker with no dispatch ledger takes no assignments.
pub(crate) async fn serve_targeted(
    client: &Client,
    provider: &Arc<AcaWorkerProvider>,
    cancel: &CancellationToken,
) -> Result<(), WorkerError> {
    let Some(ledger) = provider.dispatch_ledger() else {
        return Ok(());
    };
    let worker_id = ledger.worker_id().clone();
    let kind = ProviderKind::AzureContainerApps;
    let mut dispatches = subscribe_verified(client, subjects::worker_dispatch(kind, &worker_id)).await?;
    let mut cleanups = subscribe_verified_context(client, subjects::worker_cleanup(kind, &worker_id)).await?;
    let (client, provider, cancel) = (client.clone(), Arc::clone(provider), cancel.clone());
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                next = dispatches.next() => {
                    let Some(message) = next else { break };
                    let (client, provider, worker_id) = (client.clone(), Arc::clone(&provider), worker_id.clone());
                    tokio::spawn(async move { answer_dispatch(&client, &provider, &worker_id, message).await });
                }
                next = cleanups.next() => {
                    let Some(verified) = next else { break };
                    let (client, provider) = (client.clone(), Arc::clone(&provider));
                    tokio::spawn(async move { answer_cleanup(&client, &provider, verified).await });
                }
            }
        }
    });
    Ok(())
}

async fn answer_dispatch(
    client: &Client,
    provider: &AcaWorkerProvider,
    worker_id: &WorkerId,
    message: async_nats::Message,
) {
    let reply = match decode_verified::<ProviderDispatchPayload>(&message.payload, Some(worker_id)) {
        Err(error) => ProviderDispatchReply::DispatchRejected {
            decode_error: error.to_string(),
        },
        Ok(dispatch) => match provider.lease_dispatch(&dispatch).await {
            Ok(lease) => ProviderDispatchReply::Granted(lease),
            Err(error) => ProviderDispatchReply::LaunchFailed {
                provider_error: error.to_string(),
            },
        },
    };
    publish_reply(client, message.reply, &reply).await;
}

/// Answers one cleanup for an assignment of this worker. A cleanup deletes the session its receipt names, even after a
/// restart lost the worker's own record of it, so it runs only for a request signed for exactly the lease, worker,
/// attempt and epoch it names; any other gets a failure. The signed scope also names the tenant whose credential
/// deletes the session.
async fn answer_cleanup(client: &Client, provider: &AcaWorkerProvider, verified: VerifiedRequest) {
    let VerifiedRequest { message, scope } = verified;
    let bytes = match nats_transfer::receive(client, &message).await {
        Ok(bytes) => bytes,
        Err(error) => {
            warn!(%error, "failed to receive a targeted cleanup");
            return;
        }
    };
    let request: ProviderCleanupRequest = match serde_json::from_slice(&bytes) {
        Ok(request) => request,
        Err(error) => {
            warn!(%error, "invalid targeted cleanup");
            return;
        }
    };
    let tenant = scope
        .filter(|scope| scope.matches(message.subject.as_str(), &bytes) && scope.scope().names_assignment(&request))
        .map(|scope| scope.scope().tenant.clone());
    let response = match tenant {
        Some(tenant) => provider.cleanup_dispatch(&request, &tenant).await,
        None => ProviderCleanupResponse::Failed {
            identity: request.identity.clone(),
            message: INVALID_CLEANUP_SCOPE.to_owned(),
        },
    };
    publish_reply(client, message.reply, &response).await;
}
