use std::sync::Arc;

use async_nats::Client;
use trogon_sandbox_contract::ProviderCleanupRequest;
use trogon_sandbox_protocol::{VerifiedRequest, cleanup_authority, nats_transfer, refused_cleanup};

use crate::E2bWorkerProvider;
use crate::worker::reply::publish_json;

/// Answers one cleanup request for an assignment of this worker. Cleanup destroys state, so it runs only for a request
/// signed for exactly the assignment it names; any other gets a failure.
pub(crate) async fn answer_cleanup(client: Client, e2b: Arc<E2bWorkerProvider>, verified: VerifiedRequest) {
    let VerifiedRequest { message, scope } = verified;
    let Some(reply) = message.reply.clone() else {
        return;
    };
    let Ok(bytes) = nats_transfer::receive(&client, &message).await else {
        return;
    };
    let Ok(request) = serde_json::from_slice::<ProviderCleanupRequest>(&bytes) else {
        return;
    };
    let response = match cleanup_authority(scope, message.subject.as_str(), &bytes, &request) {
        Some(authority) => e2b.cleanup_targeted(&request, &authority.tenant).await,
        None => refused_cleanup(&request),
    };
    publish_json(&client, reply, &response, "targeted cleanup").await;
}
