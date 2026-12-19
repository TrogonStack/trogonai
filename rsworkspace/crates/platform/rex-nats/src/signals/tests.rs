use std::time::Duration;

use buffa::Message;
use futures_util::StreamExt;
use trogon_nats::test_support::CoreTestServer;
use trogonai_proto::rex::v1::{Heartbeat, ScreenInvalidated};

use super::*;

#[tokio::test]
async fn heartbeat_is_published_on_core_only() {
    let server = CoreTestServer::start().await;
    let client = async_nats::connect(server.address()).await.expect("connect");
    let mut subscription = client
        .subscribe("rex.v1.host.host-a.signals.>")
        .await
        .expect("subscribe");
    let publisher = CoreSignalPublisher::new(client);
    let host = HostAlias::new("host-a").expect("host");
    let heartbeat = Heartbeat {
        adapter_instance: Some("adapter-1".to_owned()),
        state_epoch: Some("epoch-1".to_owned()),
        host_revision: Some(41),
        ..Heartbeat::default()
    };

    publisher.heartbeat(&host, &heartbeat).await.expect("heartbeat");

    let message = tokio::time::timeout(Duration::from_secs(5), subscription.next())
        .await
        .expect("heartbeat timeout")
        .expect("heartbeat message");
    assert_eq!(message.subject.as_str(), "rex.v1.host.host-a.signals.heartbeat");
    let mut payload = message.payload;
    let decoded = Heartbeat::decode(&mut payload).expect("decode");
    assert_eq!(decoded.adapter_instance.as_deref(), Some("adapter-1"));
    assert_eq!(decoded.state_epoch.as_deref(), Some("epoch-1"));
    assert_eq!(decoded.host_revision, Some(41));
}

#[tokio::test]
async fn screen_invalidation_carries_ids_but_no_screen_content() {
    let server = CoreTestServer::start().await;
    let client = async_nats::connect(server.address()).await.expect("connect");
    let mut subscription = client
        .subscribe("rex.v1.host.host-a.signals.>")
        .await
        .expect("subscribe");
    let publisher = CoreSignalPublisher::new(client);
    let host = HostAlias::new("host-a").expect("host");
    let invalidated = ScreenInvalidated {
        session_id: Some("session:8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01".to_owned()),
        block_id: Some("block:018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3".to_owned()),
        ..ScreenInvalidated::default()
    };

    publisher
        .screen_invalidated(&host, &invalidated)
        .await
        .expect("screen invalidated");

    let message = tokio::time::timeout(Duration::from_secs(5), subscription.next())
        .await
        .expect("invalidation timeout")
        .expect("invalidation message");
    assert_eq!(
        message.subject.as_str(),
        "rex.v1.host.host-a.signals.screen_invalidated"
    );
    let mut payload = message.payload;
    let decoded = ScreenInvalidated::decode(&mut payload).expect("decode");
    assert_eq!(decoded.session_id, invalidated.session_id);
    assert_eq!(decoded.block_id, invalidated.block_id);
}
