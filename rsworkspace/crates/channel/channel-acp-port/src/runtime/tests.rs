use super::{BootError, InboundSource, open_inbound};
use crate::constants::{INBOUND_ACK_WAIT, INBOUND_MAX_DELIVER};
use trogon_nats::jetstream::{ClaimBucket, NatsObjectStore};
use trogon_nats::test_support::JetStreamTestServer;

fn source<'a>(stream: &'a str, filter_subject: Option<&str>) -> InboundSource<'a> {
    InboundSource {
        stream,
        durable: "bridge-boot".to_string(),
        filter_subject: filter_subject.map(str::to_string),
        claim_bucket: ClaimBucket::default(),
    }
}

async fn provision_stream(js: &async_nats::jetstream::Context, name: &str) {
    js.create_stream(async_nats::jetstream::stream::Config {
        name: name.to_string(),
        subjects: vec![format!("{}.>", name.to_lowercase())],
        ..Default::default()
    })
    .await
    .expect("create stream");
}

async fn provision_claim_bucket(js: &async_nats::jetstream::Context) {
    NatsObjectStore::provision(
        js,
        async_nats::jetstream::object_store::Config {
            bucket: ClaimBucket::default().to_string(),
            ..Default::default()
        },
    )
    .await
    .expect("claim bucket");
}

/// The stream is the gateway's. A bridge that created it, or started without
/// it, would look healthy while nothing ever reached it.
#[tokio::test]
async fn a_missing_stream_is_a_boot_failure_that_names_it() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    provision_claim_bucket(&js).await;

    let Err(error) = open_inbound(&js, source("NOWHERE", None)).await else {
        panic!("a bridge must not start without its stream");
    };
    assert!(matches!(error, BootError::StreamMissing { .. }), "{error:?}");
    assert!(error.to_string().contains("'NOWHERE'"), "{error}");
}

/// Without the claim bucket an oversized message arrives one day and cannot be
/// redeemed, so its absence fails the boot instead.
#[tokio::test]
async fn a_missing_claim_bucket_is_a_boot_failure() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    provision_stream(&js, "INBOUND").await;

    let Err(error) = open_inbound(&js, source("INBOUND", None)).await else {
        panic!("a bridge must not start without its claim bucket");
    };
    assert!(matches!(error, BootError::ClaimBucketMissing { .. }), "{error:?}");
}

/// The consumer gets the delivery settings the pipeline's heartbeat is built
/// against, plus the bridge's own subject filter, and binding twice reuses it.
#[tokio::test]
async fn the_consumer_carries_the_pipeline_settings_and_the_bridge_filter() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    provision_stream(&js, "FILTERED").await;
    provision_claim_bucket(&js).await;

    open_inbound(&js, source("FILTERED", Some("filtered.message_create")))
        .await
        .expect("binds");
    open_inbound(&js, source("FILTERED", Some("filtered.message_create")))
        .await
        .expect("a restart binds the same durable");

    let mut stream = js.get_stream("FILTERED").await.expect("stream");
    let info = stream.consumer_info("bridge-boot").await.expect("consumer");
    assert_eq!(info.config.filter_subject, "filtered.message_create");
    assert_eq!(info.config.ack_wait, INBOUND_ACK_WAIT);
    assert_eq!(info.config.max_deliver, INBOUND_MAX_DELIVER);
    assert_eq!(
        info.config.deliver_policy,
        async_nats::jetstream::consumer::DeliverPolicy::New
    );
    assert_eq!(stream.info().await.expect("info").state.consumer_count, 1);
}
