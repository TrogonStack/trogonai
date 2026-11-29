use std::sync::Arc;

use async_nats::{Client, Message};
use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderDispatchPayload, ProviderDispatchReply, WorkerId};
use trogon_sandbox_protocol::{VerifiedRequest, cleanup_authority, decode_verified, nats_transfer, refused_cleanup};

use crate::{ModalProvider, ModalWorkerError, NatsLifecycleEmitter};

/// Answers one dispatch addressed to this worker alone.
pub(crate) async fn serve_targeted_dispatch(
    client: Client,
    provider: Arc<ModalProvider>,
    worker_id: WorkerId,
    message: Message,
) -> Result<(), ModalWorkerError> {
    let reply = match decode_verified::<ProviderDispatchPayload>(&message.payload, Some(&worker_id)) {
        Err(error) => ProviderDispatchReply::DispatchRejected {
            decode_error: error.to_string(),
        },
        Ok(dispatch) => {
            let emitter = NatsLifecycleEmitter::new(client.clone(), &dispatch.lease_id);
            match provider.lease_dispatch(&emitter, &dispatch).await {
                Ok(lease) => ProviderDispatchReply::Granted(lease),
                Err(error) => ProviderDispatchReply::LaunchFailed {
                    provider_error: error.to_string(),
                },
            }
        }
    };
    if let Some(subject) = message.reply {
        client.publish(subject, serde_json::to_vec(&reply)?.into()).await?;
    }
    Ok(())
}

/// Answers one cleanup for an assignment of this worker. A cleanup ends the sandbox its receipt or its attempt tag
/// names, even after a restart lost the worker's own record of it, so it runs only for a request signed for exactly
/// the lease, worker, attempt and epoch it names; any other gets a failure.
pub(crate) async fn serve_targeted_cleanup(
    client: Client,
    provider: Arc<ModalProvider>,
    verified: VerifiedRequest,
) -> Result<(), ModalWorkerError> {
    let VerifiedRequest { message, scope } = verified;
    let Some(reply) = message.reply.clone() else {
        return Ok(());
    };
    let bytes = nats_transfer::receive(&client, &message).await?;
    let request: ProviderCleanupRequest = serde_json::from_slice(&bytes)?;
    let response = match cleanup_authority(scope, message.subject.as_str(), &bytes, &request) {
        Some(_) => provider.cleanup_dispatch(&request).await,
        None => refused_cleanup(&request),
    };
    client.publish(reply, serde_json::to_vec(&response)?.into()).await?;
    Ok(())
}
