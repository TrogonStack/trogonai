use std::time::Duration;

use async_nats::jetstream::stream::Config;
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_nats::test_support::JetStreamTestServer;

use super::*;
use crate::constants::EVENT_STREAM_NAME;

#[test]
fn operator_provisioning_definition_matches_the_validated_contract() {
    let value: serde_json::Value =
        serde_json::from_str(include_str!("../../../provisioning/rex-events-stream.json")).expect("provisioning json");
    let expected = expected_stream_config();

    assert_eq!(value["name"], EVENT_STREAM_NAME);
    assert_eq!(value["subjects"], serde_json::json!([EVENT_STREAM_FILTER]));
    assert_eq!(value["retention"], "limits");
    assert_eq!(value["storage"], "file");
    assert_eq!(value["discard"], "old");
    assert_eq!(value["num_replicas"], 3);
    assert_eq!(value["max_bytes"].as_i64(), Some(expected.max_bytes));
    assert_eq!(
        value["max_msg_size"].as_i64(),
        Some(i64::from(expected.max_message_size))
    );
    assert_eq!(value["max_age"].as_u64(), Some(expected.max_age.as_nanos() as u64));
    assert_eq!(
        value["duplicate_window"].as_u64(),
        Some(expected.duplicate_window.as_nanos() as u64)
    );
    assert_eq!(value["allow_rollup_hdrs"], false);
}

fn single_node_config() -> Config {
    let mut config = expected_stream_config();
    config.num_replicas = 1;
    config
}

async fn wait_for_messages(stream: &async_nats::jetstream::stream::Stream, expected: u64) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let info = stream.get_info().await.expect("stream info");
            if info.state.messages == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("stream did not reach the expected message count");
}

#[tokio::test]
async fn accepts_the_operator_provisioned_stream_shape() {
    let server = JetStreamTestServer::start().await;
    let jetstream = server.jetstream().await;
    jetstream
        .create_stream(single_node_config())
        .await
        .expect("create stream");
    let client = NatsJetStreamClient::new(jetstream);

    validate_event_stream(&client).await.expect("valid stream");
}

#[tokio::test]
async fn refuses_a_missing_stream() {
    let server = JetStreamTestServer::start().await;
    let client = NatsJetStreamClient::new(server.jetstream().await);

    assert_eq!(
        validate_event_stream(&client).await,
        Err(StreamValidationError::Missing(EVENT_STREAM_NAME.to_owned()))
    );
}

#[tokio::test]
async fn refuses_a_stream_with_the_wrong_retention() {
    let server = JetStreamTestServer::start().await;
    let jetstream = server.jetstream().await;
    jetstream
        .create_stream(single_node_config())
        .await
        .expect("create stream");
    let mut wrong = single_node_config();
    wrong.max_age = Duration::from_secs(60);
    wrong.duplicate_window = Duration::from_secs(30);
    jetstream.update_stream(wrong).await.expect("update stream");
    let client = NatsJetStreamClient::new(jetstream);

    assert!(matches!(
        validate_event_stream(&client).await,
        Err(StreamValidationError::Mismatch { field: "max_age", .. })
    ));
}

#[tokio::test]
async fn stream_filter_is_disjoint_from_requests_replies_input_and_signals() {
    let server = JetStreamTestServer::start().await;
    let jetstream = server.jetstream().await;
    let stream = jetstream
        .create_stream(single_node_config())
        .await
        .expect("create stream");
    let client = server.client().await;

    for subject in [
        "rex.v1.host.host-a.requests.agent.build-agent.RexAdapter.SendInput",
        "rex.v1.host.host-a.requests.agent.build-agent.block.018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3.RexAdapter.SendInput",
        "rex.v1.host.host-a.signals.heartbeat",
        "rex.v1.host.host-a.signals.screen_invalidated",
        "_INBOX.rex.agent.build-agent.reply",
    ] {
        client.publish(subject, "not durable".into()).await.expect("publish");
    }
    client
        .publish(
            "rex.v1.host.host-a.events.session.8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01.created",
            "durable".into(),
        )
        .await
        .expect("publish event");
    client.flush().await.expect("flush");

    wait_for_messages(&stream, 1).await;
    assert_eq!(stream.get_info().await.expect("info").state.messages, 1);
}
