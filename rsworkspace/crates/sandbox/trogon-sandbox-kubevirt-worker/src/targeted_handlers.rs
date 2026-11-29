use std::sync::Arc;

use async_nats::{Client, Message};
use futures::stream::{self, BoxStream, StreamExt};
use trogon_sandbox_contract::{
    ProviderCleanupRequest, ProviderDispatchPayload, ProviderDispatchReply, ProviderKind, WorkerId,
};
use trogon_sandbox_protocol::{
    VerifiedRequest, cleanup_authority, decode_verified, nats_transfer, refused_cleanup, subjects, subscribe_verified,
    subscribe_verified_context,
};
use trogon_sandbox_ssh_gateway::TerminalHub;

use crate::{KubeVirtWorkerError, NatsLifecycleEmitter, WorkerProvider};

pub(crate) async fn targeted_subjects(
    client: &Client,
    provider: &dyn WorkerProvider,
    worker: &WorkerId,
) -> Result<(BoxStream<'static, Message>, BoxStream<'static, VerifiedRequest>), KubeVirtWorkerError> {
    let Some(endpoint) = provider.targeted_dispatch() else {
        return Ok((stream::pending().boxed(), stream::pending().boxed()));
    };
    if endpoint.ledger.worker_id() != worker {
        return Err(KubeVirtWorkerError::WorkerMismatch);
    }
    let dispatch = subscribe_verified(client, subjects::worker_dispatch(ProviderKind::KubeVirt, worker)).await?;
    let cleanup = subscribe_verified_context(client, subjects::worker_cleanup(ProviderKind::KubeVirt, worker)).await?;
    Ok((dispatch.boxed(), cleanup.boxed()))
}

pub(crate) async fn serve_dispatch(
    client: Client,
    provider: Arc<dyn WorkerProvider>,
    message: Message,
) -> Result<(), KubeVirtWorkerError> {
    let Some(endpoint) = provider.targeted_dispatch() else {
        return Ok(());
    };
    let response = match decode_verified::<ProviderDispatchPayload>(&message.payload, Some(endpoint.ledger.worker_id()))
    {
        Ok(dispatch) => {
            let emitter = NatsLifecycleEmitter::new(client.clone(), &dispatch.lease_id);
            match endpoint.lease(&dispatch, &emitter).await {
                Ok(lease) => ProviderDispatchReply::Granted(lease),
                Err(error) => ProviderDispatchReply::LaunchFailed {
                    provider_error: error.to_string(),
                },
            }
        }
        Err(error) => ProviderDispatchReply::DispatchRejected {
            decode_error: error.to_string(),
        },
    };
    if let Some(reply) = message.reply {
        client.publish(reply, serde_json::to_vec(&response)?.into()).await?;
    }
    Ok(())
}

pub(crate) async fn serve_cleanup(
    client: Client,
    provider: Arc<dyn WorkerProvider>,
    terminals: Arc<TerminalHub>,
    verified: VerifiedRequest,
) -> Result<(), KubeVirtWorkerError> {
    let VerifiedRequest { message, scope } = verified;
    let Some(reply) = message.reply.clone() else {
        return Ok(());
    };
    let body = nats_transfer::receive(&client, &message).await?;
    let request: ProviderCleanupRequest = serde_json::from_slice(&body)?;
    let response = match (
        cleanup_authority(scope, message.subject.as_str(), &body, &request),
        provider.targeted_dispatch(),
    ) {
        (Some(scope), Some(endpoint)) => {
            endpoint
                .cleanup(
                    &request,
                    &scope.tenant,
                    terminals.close_lease(&request.identity.lease_id),
                )
                .await
        }
        _ => refused_cleanup(&request),
    };
    client.publish(reply, serde_json::to_vec(&response)?.into()).await?;
    Ok(())
}
