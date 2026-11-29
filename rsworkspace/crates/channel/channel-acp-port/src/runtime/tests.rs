use super::{BootError, SeedError, open_inbound, seed_principals};
use crate::constants::{INBOUND_ACK_WAIT, INBOUND_MAX_DELIVER};
use crate::delivery_limit::DeliveryLimit;
use crate::settings::{BridgeSettings, Platform, UserIdFormat};
use trogon_channel::{ChannelStore, PrincipalId, SafeToken};
use trogon_nats::jetstream::{ClaimBucket, ClaimRetention, NatsObjectStore};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::env::InMemoryEnv;

const CHAT: Platform = Platform {
    channel: "chat",
    name: "Chat",
    env_prefix: "CHAT",
    default_stream: "CHAT",
    user_ids: UserIdFormat::Signed,
};

fn settings(stream: &str, seed_users: &str) -> BridgeSettings {
    let env = InMemoryEnv::new();
    env.set("CHAT_BOT_TOKEN", "fixture-token");
    env.set("CHAT_BOT_ACCOUNT", "fixturebot");
    env.set("CHAT_INBOUND_STREAM", stream);
    env.set("CHANNEL_PREFIX", "boottest");
    env.set("CHANNEL_SEED_CHAT_USERS", seed_users);
    let Ok(settings) = BridgeSettings::from_env(&env, &CHAT) else {
        panic!("fixture settings");
    };
    settings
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
    NatsObjectStore::provision_claim_bucket(js, ClaimBucket::default(), ClaimRetention::EventSourced)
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

    let Err(error) = open_inbound(&js, &settings("NOWHERE", ""), "bridge-boot", &[]).await else {
        panic!("a bridge must not start without its stream");
    };
    assert!(
        matches!(&error, BootError::StreamMissing { stream, .. } if stream == "NOWHERE"),
        "{error:?}"
    );
}

/// Without the claim bucket an oversized message arrives one day and cannot be
/// redeemed, so its absence fails the boot instead.
#[tokio::test]
async fn a_missing_claim_bucket_is_a_boot_failure() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    provision_stream(&js, "INBOUND").await;

    let Err(error) = open_inbound(&js, &settings("INBOUND", ""), "bridge-boot", &[]).await else {
        panic!("a bridge must not start without its claim bucket");
    };
    assert!(matches!(error, BootError::ClaimBucketMissing { .. }), "{error:?}");
}

/// The consumer gets the delivery settings the pipeline's heartbeat is built
/// against, plus the bridge's own subject filter, is named for the
/// environment, and is reused rather than duplicated by a restart.
#[tokio::test]
async fn the_consumer_carries_the_pipeline_settings_and_the_bridge_filter() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    provision_stream(&js, "FILTERED").await;
    provision_claim_bucket(&js).await;
    let settings = settings("FILTERED", "");

    for _boot in 0..2 {
        open_inbound(&js, &settings, "bridge-boot", &["filtered.message_create".to_string()])
            .await
            .expect("binds");
    }

    let mut stream = js.get_stream("FILTERED").await.expect("stream");
    let info = stream.consumer_info("bridge-boot-boottest").await.expect("consumer");
    assert_eq!(info.config.filter_subjects, ["filtered.message_create"]);
    assert_eq!(info.config.ack_wait, INBOUND_ACK_WAIT);
    assert_eq!(info.config.max_deliver, INBOUND_MAX_DELIVER);
    assert_eq!(
        info.config.deliver_policy,
        async_nats::jetstream::consumer::DeliverPolicy::New
    );
    assert_eq!(stream.info().await.expect("info").state.consumer_count, 1);
}

#[tokio::test]
async fn configured_principals_resolve_to_the_same_endpoints_after_restart() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let settings = settings("CHAT", "42,7,42");
    let store = ChannelStore::ensure(&js, &settings.channel_prefix)
        .await
        .expect("channel store");
    seed_principals(&store, &settings).await.expect("initial seeding");
    seed_principals(&store, &settings).await.expect("restart seeding");
    for user in [42_i64, 7] {
        let endpoint = settings.account.endpoint_for(&SafeToken::from(user));
        assert_eq!(
            store.principal_for(&endpoint).await.expect("principal lookup"),
            Some(PrincipalId::new(format!("chat-{user}")).expect("principal id"))
        );
        assert!(
            store
                .conversation_for(&trogon_channel::ConversationKey::new(endpoint.clone(), None))
                .await
                .expect("conversation lookup")
                .is_none()
        );
    }
    let unknown = settings.account.endpoint_for(&SafeToken::from(8_i64));
    assert!(
        store
            .principal_for(&unknown)
            .await
            .expect("unknown principal")
            .is_none()
    );
}

#[tokio::test]
async fn empty_seed_configuration_does_not_touch_storage_and_write_failure_propagates() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let empty = settings("CHAT", "");
    let store = ChannelStore::ensure(&js, &empty.channel_prefix)
        .await
        .expect("channel store");
    js.delete_key_value("channel_principals_boottest")
        .await
        .expect("remove principal bucket");
    seed_principals(&store, &empty)
        .await
        .expect("empty seed does not access missing bucket");
    let error = seed_principals(&store, &settings("CHAT", "42"))
        .await
        .expect_err("seed write must fail");
    assert!(matches!(error, SeedError::Store(_)), "{error:?}");
}

/// A durable that already exists keeps the settings it was created with, so
/// the delivery limit the bridge settles dead letters by is read back from the
/// consumer rather than assumed from this build's configuration.
#[tokio::test]
async fn the_delivery_limit_is_the_existing_consumers_own() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    provision_stream(&js, "OLDER").await;
    provision_claim_bucket(&js).await;
    js.get_stream("OLDER")
        .await
        .expect("stream")
        .create_consumer(async_nats::jetstream::consumer::pull::Config {
            durable_name: Some("bridge-boot-boottest".to_string()),
            max_deliver: 3,
            ..Default::default()
        })
        .await
        .expect("an older deployment's consumer");

    let inbound = open_inbound(&js, &settings("OLDER", ""), "bridge-boot", &[])
        .await
        .expect("binds");
    assert_eq!(inbound.limit, DeliveryLimit::from_max_deliver(3));
    assert_ne!(inbound.limit, DeliveryLimit::from_max_deliver(INBOUND_MAX_DELIVER));
}

/// A platform waiting on an immediate answer (a Slack slash command) gets one
/// at once, empty, whatever the request: the message itself is answered from
/// the stream.
#[tokio::test]
async fn acknowledged_requests_are_answered_at_once_and_empty() {
    let server = JetStreamTestServer::start().await;
    let nats = server.client().await;
    let requests = nats
        .subscribe("slack-primary.respond.command.>")
        .await
        .expect("subscribe");
    let responder = tokio::spawn(super::acknowledge(nats.clone(), requests));

    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        nats.request("slack-primary.respond.command.new", "command=%2Fnew".into()),
    )
    .await
    .expect("answered within Slack's deadline")
    .expect("a reply");
    assert!(reply.payload.is_empty(), "an empty reply is a plain acknowledgement");
    responder.abort();
}

/// A durable created by an earlier build keeps the filters it was created
/// with. A build that reads more subjects (Slack slash commands) updates them
/// at boot rather than leave the new subjects unread.
#[tokio::test]
async fn a_durable_with_older_filters_is_updated_to_the_ones_this_build_reads() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    provision_stream(&js, "SLACKISH").await;
    provision_claim_bucket(&js).await;
    let settings = settings("SLACKISH", "");
    open_inbound(&js, &settings, "bridge-boot", &["slackish.event.>".to_string()])
        .await
        .expect("an older build binds");

    let wanted = ["slackish.event.>".to_string(), "slackish.command.>".to_string()];
    open_inbound(&js, &settings, "bridge-boot", &wanted)
        .await
        .expect("this build binds");

    let mut stream = js.get_stream("SLACKISH").await.expect("stream");
    let info = stream.consumer_info("bridge-boot-boottest").await.expect("consumer");
    assert_eq!(info.config.filter_subjects, wanted);
    assert_eq!(
        stream.info().await.expect("info").state.consumer_count,
        1,
        "updated, not duplicated"
    );
}
