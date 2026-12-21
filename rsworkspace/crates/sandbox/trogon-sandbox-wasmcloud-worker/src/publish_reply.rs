use async_nats::{Client, Subject};
use bytes::Bytes;
use tracing::warn;

/// Publishes an already encoded reply, doing nothing when the request carried no reply subject.
pub(crate) async fn publish_encoded(client: &Client, reply: Option<Subject>, body: serde_json::Result<Vec<u8>>) {
    let encoded = body.inspect_err(|error| warn!(%error, "failed to encode reply"));
    if let (Some(reply), Ok(body)) = (reply, encoded) {
        client.publish(reply, Bytes::from(body)).await.ok();
    }
}
