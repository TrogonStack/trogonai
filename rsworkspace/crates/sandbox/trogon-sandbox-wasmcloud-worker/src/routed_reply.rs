use std::sync::Arc;

use async_nats::{Client, Message};
use trogon_sandbox_contract::LeaseId;

use crate::publish_reply::publish_encoded;
use crate::{RoutedVerb, WasmcloudProvider};

/// Answers a routed verb for a lease this worker holds. Anything for another lease is left to the
/// worker that owns it.
pub(crate) async fn handle_verb(client: Client, provider: Arc<WasmcloudProvider>, verb: RoutedVerb, msg: Message) {
    let Some(lease) = msg.subject.split('.').nth(4).map(LeaseId::new) else {
        return;
    };
    if provider.knows_lease(&lease).await {
        publish_encoded(&client, msg.reply, verb.unsupported_reply()).await;
    }
}
