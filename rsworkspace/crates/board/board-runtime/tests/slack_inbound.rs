#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;

use async_nats::jetstream::{
    self,
    consumer::{DeliverPolicy, pull},
    kv,
};
use board_domain::{
    board::{
        AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorSyncGrant, Grant, Grantee, Permission,
        Principal,
    },
    slack_inbound::{SettleOutcome, SlackInboundEvent, SlackInboundEventCase},
    thread::{ActorProfile, Content, SlackImportOrigin},
    watcher::Owner,
};
use board_runtime::{
    Store,
    access::{Caller, SlackRootImport},
    slack_inbound::SlackReply,
    test_support::Server,
};
use futures_util::{StreamExt, TryStreamExt, future::join_all};
use trogon_decider::{EventData, EventDecode};

const BOARD: &str = "brd-01jd0000000000000000000000";
const CHANNEL: &str = "support/slack";
const KEY: &str = "support";
const EXTERNAL_CHANNEL: &str = "support:C0123ABC";
const EXTERNAL_THREAD: &str = "support:C0123ABC:1730000000.000001";
const EVENT_TYPE: &str = "Trogon-Event-Type";
const RECEIVED: &str = "trogonai.board.slack_inbound.v1.ReplyReceived";
const SETTLED: &str = "trogonai.board.slack_inbound.v1.ReplySettled";
const PARALLEL: usize = 8;

fn caller(principal: Principal, rights: &[Permission]) -> Caller {
    let can_create_board = matches!(principal, Principal::Person(_));
    Caller {
        access: AccessContext {
            principal,
            github: None,
            groups: BTreeSet::new(),
            role_cap: rights.iter().copied().collect(),
            delegated_cap: None,
        },
        can_create_board,
        profile: None,
        profile_details: None,
        credential_until: None,
    }
}

fn display() -> ActorProfile {
    ActorProfile {
        name: "Ada".into(),
        avatar: None,
        workflow_repository: None,
        workflow_repository_id: None,
    }
}

struct Fixture {
    broker: Server,
    store: Store,
    manager: Caller,
    connector: Caller,
    channel: ChannelPath,
    thread: String,
}

impl Fixture {
    async fn start() -> anyhow::Result<Self> {
        let broker = Server::start().await;
        let store = Store::open(broker.jetstream().await).await?;
        let manager = caller(
            Principal::Person("manager".to_owned().try_into()?),
            &[Permission::Read, Permission::Post, Permission::Manage],
        );
        let connector = caller(
            Principal::Workload("connector".to_owned().try_into()?),
            &[Permission::Read, Permission::Post],
        );
        let channel: ChannelPath = CHANNEL.parse()?;
        for action in [
            BoardAction::Create {
                name: "Slack inbound fixture".into(),
            },
            BoardAction::CreateChannel { path: channel.clone() },
            BoardAction::Grant(Grant {
                id: "channel-manager".into(),
                pattern: ChannelPattern::Exact(channel.clone()),
                grantee: Grantee::Individual(manager.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            }),
            BoardAction::Grant(Grant {
                id: "connector".into(),
                pattern: ChannelPattern::Exact(channel.clone()),
                grantee: Grantee::Individual(connector.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post]),
            }),
            BoardAction::SetConnectorSync(ConnectorSyncGrant {
                channel: channel.clone(),
                workload_id: "connector".to_owned().try_into()?,
                key: KEY.into(),
                enabled: true,
            }),
        ] {
            store.mutate_board(BOARD, &manager, action).await?;
        }
        let root = store
            .import_slack_root(
                BOARD,
                &connector,
                SlackRootImport {
                    channel: &channel,
                    key: KEY,
                    id: "linked-root",
                    external_thread: EXTERNAL_THREAD,
                    actor_profile: "support:user:U0123ABC",
                    display: display(),
                    content: Content {
                        markdown: "Linked root".into(),
                        ..Default::default()
                    },
                    origin: Some(SlackImportOrigin {
                        channel: EXTERNAL_CHANNEL.into(),
                        thread: EXTERNAL_THREAD.into(),
                        message: "1730000000.000001".into(),
                    }),
                    no_sync: false,
                },
            )
            .await?;
        Ok(Self {
            broker,
            store,
            manager,
            connector,
            channel,
            thread: root.thread_id,
        })
    }

    /// Another Board service process on the same broker.
    async fn replica(&self) -> anyhow::Result<Store> {
        Store::open(self.broker.jetstream().await).await
    }

    fn reply(&self, message: &str) -> SlackReply {
        SlackReply {
            thread: self.thread.clone(),
            key: KEY.into(),
            origin: SlackImportOrigin {
                channel: EXTERNAL_CHANNEL.into(),
                thread: EXTERNAL_THREAD.into(),
                message: message.into(),
            },
            author: "support:user:U0456DEF".into(),
            display: display(),
            content: Content {
                markdown: format!("Reply {message}"),
                ..Default::default()
            },
        }
    }

    async fn tick(&self, store: &Store) -> anyhow::Result<()> {
        let connector = self.connector.clone();
        store
            .tick_slack_replies(BOARD, async move |_owner: &Owner| Ok(Some(connector.clone())))
            .await
    }

    /// Every event recorded on this thread's inbound queue subject.
    async fn queue_events(&self) -> anyhow::Result<Vec<(String, SlackInboundEvent)>> {
        let stream = self.broker.jetstream().await.get_stream("BOARD_EVENTS").await?;
        let consumer = stream
            .create_consumer(pull::OrderedConfig {
                filter_subject: format!("trogonai.board.v1.events.{BOARD}.slack_inbound.{}", self.thread),
                deliver_policy: DeliverPolicy::All,
                ..Default::default()
            })
            .await?;
        let count = consumer.cached_info().num_pending;
        let mut messages = consumer.messages().await?;
        let mut events = Vec::new();
        for _ in 0..count {
            let message = messages.next().await.expect("queue consumer ended")?;
            let kind = message
                .headers
                .as_ref()
                .and_then(|headers| headers.get(EVENT_TYPE))
                .expect("event type header")
                .to_string();
            let event = SlackInboundEvent::decode(EventData::new(&kind, &message.payload))?
                .into_decoded()
                .expect("known queue event");
            events.push((kind, event));
        }
        Ok(events)
    }

    async fn kinds(&self) -> anyhow::Result<Vec<String>> {
        Ok(self.queue_events().await?.into_iter().map(|(kind, _)| kind).collect())
    }

    async fn replies(&self, message: &str) -> anyhow::Result<usize> {
        let state = self.store.read_thread(BOARD, &self.manager, &self.thread).await?;
        Ok(state
            .messages()
            .filter(|item| {
                item.slack_origin
                    .as_option()
                    .and_then(|metadata| metadata.origin.as_option())
                    .is_some_and(|origin| origin.message == message)
            })
            .count())
    }
}

fn received_id(event: &SlackInboundEvent) -> String {
    match &event.event {
        Some(SlackInboundEventCase::ReplyReceived(item)) => item.id.clone(),
        _ => panic!("expected a received reply"),
    }
}

fn settled_outcome(event: &SlackInboundEvent) -> SettleOutcome {
    match &event.event {
        Some(SlackInboundEventCase::ReplySettled(item)) => item.outcome.as_known().expect("known outcome"),
        _ => panic!("expected a settled reply"),
    }
}

#[tokio::test]
async fn concurrent_duplicate_deliveries_are_recorded_once() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let mut stores = Vec::new();
    for _ in 0..PARALLEL {
        stores.push(fixture.replica().await?);
    }
    let reply = fixture.reply("1730000000.000002");

    let results = join_all(
        stores
            .iter()
            .map(|store| store.enqueue_slack_reply(BOARD, &fixture.connector, reply.clone())),
    )
    .await;

    for result in results {
        result?;
    }
    assert_eq!(fixture.kinds().await?, [RECEIVED]);
    fixture
        .store
        .enqueue_slack_reply(BOARD, &fixture.connector, reply)
        .await?;
    assert_eq!(fixture.kinds().await?, [RECEIVED]);
    Ok(())
}

#[tokio::test]
async fn concurrent_process_managers_settle_a_reply_exactly_once() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let message = "1730000000.000002";
    fixture
        .store
        .enqueue_slack_reply(BOARD, &fixture.connector, fixture.reply(message))
        .await?;
    let mut stores = Vec::new();
    for _ in 0..PARALLEL {
        stores.push(fixture.replica().await?);
    }

    let results = join_all(stores.iter().map(|store| fixture.tick(store))).await;

    for result in results {
        result?;
    }
    assert_eq!(fixture.kinds().await?, [RECEIVED, SETTLED]);
    assert_eq!(fixture.replies(message).await?, 1);
    fixture.tick(&fixture.store).await?;
    assert_eq!(fixture.kinds().await?, [RECEIVED, SETTLED]);
    let events = fixture.queue_events().await?;
    assert_eq!(settled_outcome(&events[1].1), SettleOutcome::SETTLE_OUTCOME_IMPORTED);
    Ok(())
}

#[tokio::test]
async fn a_crash_between_import_and_settle_completes_without_a_second_import() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let message = "1730000000.000002";
    let reply = fixture.reply(message);
    fixture
        .store
        .enqueue_slack_reply(BOARD, &fixture.connector, reply.clone())
        .await?;
    let id = received_id(&fixture.queue_events().await?[0].1);
    // The process manager imported the reply and stopped before settling it.
    fixture
        .store
        .import_slack_reply(
            BOARD,
            &fixture.connector,
            &fixture.thread,
            SlackRootImport {
                channel: &fixture.channel,
                key: KEY,
                id: &format!("inbound:{id}"),
                external_thread: EXTERNAL_THREAD,
                actor_profile: &reply.author,
                display: reply.display.clone(),
                content: reply.content.clone(),
                origin: Some(reply.origin.clone()),
                no_sync: true,
            },
        )
        .await?;
    assert_eq!(fixture.kinds().await?, [RECEIVED]);

    fixture.tick(&fixture.replica().await?).await?;

    let events = fixture.queue_events().await?;
    assert_eq!(fixture.kinds().await?, [RECEIVED, SETTLED]);
    assert_eq!(settled_outcome(&events[1].1), SettleOutcome::SETTLE_OUTCOME_IMPORTED);
    assert_eq!(fixture.replies(message).await?, 1);
    Ok(())
}

#[tokio::test]
async fn replies_of_one_thread_import_in_arrival_order() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let messages = ["1730000000.000003", "1730000000.000002", "1730000000.000004"];
    for message in messages {
        fixture
            .store
            .enqueue_slack_reply(BOARD, &fixture.connector, fixture.reply(message))
            .await?;
    }

    for _ in messages {
        fixture.tick(&fixture.store).await?;
    }

    let state = fixture
        .store
        .read_thread(BOARD, &fixture.manager, &fixture.thread)
        .await?;
    let imported: Vec<String> = state
        .messages()
        .filter_map(|item| {
            let origin = item.slack_origin.as_option()?.origin.as_option()?;
            (origin.message != "1730000000.000001").then(|| origin.message.clone())
        })
        .collect();
    assert_eq!(imported, messages);
    assert_eq!(fixture.kinds().await?.iter().filter(|kind| *kind == SETTLED).count(), 3);
    Ok(())
}

#[tokio::test]
async fn the_legacy_kv_queue_drains_into_the_stream_once() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let js: jetstream::Context = fixture.broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: "board-slack-inbound".into(),
            history: 1,
            ..Default::default()
        })
        .await?;
    let message = "1730000000.000002";
    let legacy = serde_json::to_vec(&serde_json::json!([{
        "id": "01JD0000000000000000000001",
        "owner": fixture.connector.owner(),
        "channel": fixture.channel,
        "reply": fixture.reply(message),
    }]))?;
    bucket.put(BOARD, legacy.clone().into()).await?;
    let first = fixture.replica().await?;
    let second = fixture.replica().await?;

    let (left, right) = tokio::join!(fixture.tick(&first), fixture.tick(&second));
    left?;
    right?;

    assert!(bucket.get(BOARD).await?.is_none());
    let events = fixture.queue_events().await?;
    assert_eq!(fixture.kinds().await?, [RECEIVED, SETTLED]);
    assert_eq!(received_id(&events[0].1), "01JD0000000000000000000001");
    assert_eq!(fixture.replies(message).await?, 1);

    // A replica that still ran the old code wrote the same queue back.
    bucket.put(BOARD, legacy.into()).await?;
    fixture.tick(&fixture.replica().await?).await?;

    assert!(bucket.get(BOARD).await?.is_none());
    assert_eq!(fixture.kinds().await?, [RECEIVED, SETTLED]);
    assert_eq!(fixture.replies(message).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_bad_legacy_item_is_quarantined_without_blocking_the_queue() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let js: jetstream::Context = fixture.broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: "board-slack-inbound".into(),
            history: 1,
            ..Default::default()
        })
        .await?;
    let good = "1730000000.000002";
    let mut stray = fixture.reply("1730000000.000003");
    stray.thread = "not-a-thread".into();
    let malformed = serde_json::json!({ "id": "01JD0000000000000000000004" });
    let bad = serde_json::json!({
        "id": "01JD0000000000000000000002",
        "owner": fixture.connector.owner(),
        "channel": fixture.channel,
        "reply": stray,
    });
    let reused = serde_json::json!({
        "id": "01JD0000000000000000000001",
        "owner": fixture.connector.owner(),
        "channel": fixture.channel,
        "reply": fixture.reply("1730000000.000005"),
    });
    let legacy = serde_json::to_vec(&serde_json::json!([
        {
            "id": "01JD0000000000000000000001",
            "owner": fixture.connector.owner(),
            "channel": fixture.channel,
            "reply": fixture.reply(good),
        },
        bad,
        malformed,
        reused,
    ]))?;
    let revision = bucket.put(BOARD, legacy.into()).await?;

    fixture.tick(&fixture.store).await?;

    assert!(bucket.get(BOARD).await?.is_none());
    assert_eq!(fixture.kinds().await?, [RECEIVED, SETTLED]);
    assert_eq!(fixture.replies(good).await?, 1);
    let quarantined = |slot: &str, reason: &str| format!("quarantine.{BOARD}.{revision}.{slot}.{reason}");
    let mut keys: Vec<String> = bucket.keys().await?.try_collect().await?;
    keys.sort();
    assert_eq!(
        keys,
        [
            quarantined("1", "invalid_thread"),
            quarantined("2", "malformed"),
            quarantined("3", "duplicate_id"),
        ]
    );
    let kept: serde_json::Value = serde_json::from_slice(
        &bucket
            .get(quarantined("1", "invalid_thread"))
            .await?
            .expect("quarantined item"),
    )?;
    assert_eq!(kept, bad);
    let kept: serde_json::Value = serde_json::from_slice(
        &bucket
            .get(quarantined("3", "duplicate_id"))
            .await?
            .expect("quarantined item"),
    )?;
    assert_eq!(kept, reused);

    let later = "1730000000.000006";
    fixture
        .store
        .enqueue_slack_reply(BOARD, &fixture.connector, fixture.reply(later))
        .await?;
    fixture.tick(&fixture.store).await?;

    assert_eq!(fixture.replies(later).await?, 1);
    assert_eq!(fixture.kinds().await?, [RECEIVED, SETTLED, RECEIVED, SETTLED]);
    Ok(())
}

#[tokio::test]
async fn a_malformed_legacy_queue_is_quarantined_whole() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let js: jetstream::Context = fixture.broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: "board-slack-inbound".into(),
            history: 1,
            ..Default::default()
        })
        .await?;
    let revision = bucket.put(BOARD, "not a queue".into()).await?;
    let message = "1730000000.000002";

    fixture
        .store
        .enqueue_slack_reply(BOARD, &fixture.connector, fixture.reply(message))
        .await?;
    fixture.tick(&fixture.store).await?;

    assert!(bucket.get(BOARD).await?.is_none());
    let key = format!("quarantine.{BOARD}.{revision}.entry.malformed");
    assert_eq!(bucket.get(&key).await?.as_deref(), Some(b"not a queue".as_slice()));
    assert_eq!(fixture.replies(message).await?, 1);
    assert_eq!(fixture.kinds().await?, [RECEIVED, SETTLED]);
    Ok(())
}
