use std::collections::HashMap;
use std::sync::Arc;

use async_nats::Client;
use async_nats::jetstream;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use trogon_sandbox_contract::{LeaseId, LeaseRequest, ProviderDispatchPayload, ProviderDispatchReply, ProviderLease};
use trogon_sandbox_protocol::{
    Provider, ProviderError, RedispatchGuard, decode_verified, dispatch_failure_reply, with_lifecycle,
};

use crate::DaytonaWorkerError;

/// The cancellation token of every lease whose launch is in flight.
pub(crate) type ActiveLeases = Arc<Mutex<HashMap<LeaseId, CancellationToken>>>;

async fn launch(
    request: &LeaseRequest,
    lease_id: &LeaseId,
    js: &jetstream::Context,
    provider: &Arc<dyn Provider>,
    active: &ActiveLeases,
) -> Result<ProviderLease, ProviderError> {
    active.lock().await.insert(lease_id.clone(), CancellationToken::new());
    let result = with_lifecycle(lease_id, js, provider.lease(request, lease_id)).await;
    active.lock().await.remove(lease_id);
    result
}

/// Launches the lease one dispatch names and replies with the grant or the reason it failed. A redelivered dispatch
/// gets the first grant instead of a second sandbox.
pub(crate) async fn handle_lease_msg(
    message: async_nats::Message,
    client: Client,
    js: jetstream::Context,
    provider: Arc<dyn Provider>,
    active: ActiveLeases,
    grants: Arc<RedispatchGuard>,
) -> Result<(), DaytonaWorkerError> {
    let payload = match decode_verified::<ProviderDispatchPayload>(&message.payload, None) {
        Ok(payload) => payload,
        Err(error) => {
            warn!(%error, "invalid dispatch payload");
            if let Some(reply) = message.reply {
                let rejected = ProviderDispatchReply::DispatchRejected {
                    decode_error: error.to_string(),
                };
                client.publish(reply, serde_json::to_vec(&rejected)?.into()).await?;
            }
            return Ok(());
        }
    };
    info!(lease_id = %payload.lease_id, "lease accepted");
    let result = grants
        .get_or_launch(&payload.lease_id, || {
            launch(&payload.request, &payload.lease_id, &js, &provider, &active)
        })
        .await;
    if let Some(reply) = message.reply {
        let body = match result {
            Ok(lease) => ProviderDispatchReply::Granted(lease),
            Err(error) => dispatch_failure_reply(&error),
        };
        client.publish(reply, serde_json::to_vec(&body)?.into()).await?;
    }
    Ok(())
}
