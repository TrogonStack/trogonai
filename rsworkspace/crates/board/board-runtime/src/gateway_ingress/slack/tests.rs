use super::payload::SlackTimestamp;
use super::*;

use std::collections::BTreeSet;
use std::time::Duration;

use async_nats::jetstream;
use board_domain::board::{
    AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorKey, ConnectorSourceBinding,
    ConnectorSourceChange, ConnectorSyncGrant, ExternalChannel, Grant, Grantee, Permission, Principal,
};
use board_domain::gateway_ingress::{GatewayIntegration, ProviderLocation};
use board_domain::thread::{ActorProfile, Content, SlackImportOrigin, ThreadAction, ThreadCommand, ThreadState};
use tokio::time::{sleep, timeout};

use crate::access::Caller;
use crate::connector_identity::root_id;
use crate::gateway_ingress::{
    GatewayCommandContext, GatewayCommandExecutor, GatewayDelivery, GatewayDeliveryId, GatewayFailure,
    GatewayIdentityResolver, GatewayIngress, GatewayIngressConfig, GatewayIngressHandle, GatewayStreamBinding,
    GatewayTranslator, TranslatedCommand, gateway_command_id,
};
use crate::pull_watchers::SyncRegistration;
use crate::test_support::Server;

const BOARD: &str = "brd-01jd0000000000000000000000";
const KEY: &str = "slack-support";
const TEAM: &str = "T0123";
const CHANNEL: &str = "C0123";
const ROOT_TS: &str = "1730000000.000100";
const REPLY_TS: &str = "1730000001.000200";

fn config() -> SlackSourceConfig {
    SlackSourceConfig::new(vec![
        SlackTeamConfig::new(
            "support",
            "T0123",
            "slack-support",
            Some("U0BOT".into()),
            Some("B0BOT".into()),
        )
        .unwrap(),
    ])
    .unwrap()
}

fn delivery(event_type: &str, payload: &[u8]) -> GatewayDelivery {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("X-Slack-Event-Type", event_type);
    headers.insert("X-Slack-Team-Id", "T0123");
    GatewayDelivery {
        integration: GatewayIntegration::new("slack", "support").unwrap(),
        delivery_id: GatewayDeliveryId::new("Ev0123").unwrap(),
        subject: format!("slack-support.event.{event_type}"),
        headers,
        payload: payload.to_vec(),
        stream_sequence: 1,
        delivery_count: 1,
    }
}

async fn translate(event_type: &str, payload: &[u8]) -> Vec<TranslatedCommand<SlackCommand>> {
    SlackTranslator::new(config())
        .translate(&delivery(event_type, payload))
        .await
        .unwrap()
}

#[tokio::test]
async fn translates_new_root_message() {
    let commands = translate("message", include_bytes!("fixtures/message.json")).await;
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0].location,
        ProviderLocation::slack_channel("T0123", "C0123").unwrap()
    );
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(post.key, "slack-support");
    assert_eq!(post.message_ts, "1730000000.000100");
    assert_eq!(post.thread_ts, None);
    assert_eq!(post.actor.id, "U0123");
    assert_eq!(post.text, "hello from Slack");
    assert_eq!(post.source_revision, "1730000000.000100");
}

#[tokio::test]
async fn translates_thread_reply() {
    let commands = translate("message", include_bytes!("fixtures/message_reply.json")).await;
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(post.thread_ts.as_deref(), Some("1730000000.000100"));
    assert_eq!(post.message_ts, "1730000001.000200");
    assert_eq!(post.text, "a threaded reply");
}

#[tokio::test]
async fn translates_message_changed_edit() {
    let commands = translate("message", include_bytes!("fixtures/message_changed.json")).await;
    let SlackCommand::Change(SlackChangeCommand::Edit {
        key,
        message_ts,
        actor,
        text,
        source_revision,
    }) = &commands[0].command
    else {
        panic!("expected edit");
    };
    assert_eq!(key, "slack-support");
    assert_eq!(message_ts, "1730000000.000100");
    assert_eq!(actor.id, "U0123");
    assert_eq!(text, "edited text");
    assert_eq!(source_revision, "1730000002.000300");
}

#[tokio::test]
async fn translates_message_deleted() {
    let commands = translate("message", include_bytes!("fixtures/message_deleted.json")).await;
    let SlackCommand::Change(SlackChangeCommand::Delete { key, message_ts, actor }) = &commands[0].command else {
        panic!("expected delete");
    };
    assert_eq!(key, "slack-support");
    assert_eq!(message_ts, "1730000000.000100");
    assert_eq!(actor.id, "U0123");
}

#[tokio::test]
async fn translates_reaction_add_and_remove() {
    let added = translate("reaction_added", include_bytes!("fixtures/reaction_added.json")).await;
    let SlackCommand::Change(SlackChangeCommand::React {
        key,
        message_ts,
        actor,
        emoji,
        remove,
    }) = &added[0].command
    else {
        panic!("expected reaction");
    };
    assert_eq!(key, "slack-support");
    assert_eq!(message_ts, "1730000000.000100");
    assert_eq!(actor.id, "U0123");
    assert_eq!(emoji, "thumbs_up");
    assert!(!remove);

    let removed = translate("reaction_removed", include_bytes!("fixtures/reaction_removed.json")).await;
    let SlackCommand::Change(SlackChangeCommand::React { remove, .. }) = &removed[0].command else {
        panic!("expected reaction");
    };
    assert!(remove);
}

#[tokio::test]
async fn ignores_app_mentions_and_non_event_deliveries() {
    assert!(
        translate("app_mention", include_bytes!("fixtures/app_mention.json"))
            .await
            .is_empty()
    );
    assert!(translate("block_actions", b"{}").await.is_empty());
    assert!(translate("app_rate_limited", b"{}").await.is_empty());
}

#[tokio::test]
async fn drops_own_bot_echoes_before_translation() {
    assert!(
        translate("message", include_bytes!("fixtures/bot_echo.json"))
            .await
            .is_empty()
    );
}

#[test]
fn slack_timestamps_order_by_instant() {
    let earlier = SlackTimestamp::parse("1730000000.000100").unwrap();
    let later = SlackTimestamp::parse("1730000000.000200").unwrap();
    assert!(earlier < later);
    assert_eq!(SlackTimestamp::parse("1730000000.0001").unwrap(), earlier);
    assert!(SlackTimestamp::parse("not-a-ts").is_none());
}

fn caller(principal: Principal, rights: &[Permission]) -> Caller {
    Caller {
        can_create_board: matches!(principal, Principal::Person(_)),
        access: AccessContext {
            principal,
            github: None,
            groups: BTreeSet::new(),
            role_cap: rights.iter().copied().collect(),
            delegated_cap: None,
        },
        profile: None,
        profile_details: None,
        credential_until: None,
    }
}

fn integration() -> GatewayIntegration {
    GatewayIntegration::new("slack", "support").unwrap()
}

fn location() -> ProviderLocation {
    ProviderLocation::slack_channel(TEAM, CHANNEL).unwrap()
}

async fn fixture(store: &crate::Store) -> anyhow::Result<(Caller, Caller)> {
    fixture_bound_to(store, &format!("{KEY}:{TEAM}:{CHANNEL}")).await
}

async fn fixture_bound_to(store: &crate::Store, external_channel: &str) -> anyhow::Result<(Caller, Caller)> {
    let manager = caller(
        Principal::Person("manager".to_owned().try_into().unwrap()),
        &[Permission::Read, Permission::Post, Permission::Manage],
    );
    let connector = caller(
        Principal::Workload("connector".to_owned().try_into().unwrap()),
        &[Permission::Read, Permission::Post],
    );
    let channel: ChannelPath = "support/slack".parse().unwrap();
    let key = ConnectorKey::try_from(KEY.to_owned()).unwrap();
    let external = ExternalChannel::new(&key, external_channel.to_owned()).unwrap();
    for action in [
        BoardAction::Create {
            name: "Slack fixture".into(),
        },
        BoardAction::CreateChannel { path: channel.clone() },
        BoardAction::Grant(Grant {
            id: "manager".into(),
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
            workload_id: "connector".to_owned().try_into().unwrap(),
            key: KEY.into(),
            enabled: true,
        }),
        BoardAction::SetConnectorSource(ConnectorSourceChange::Bind(ConnectorSourceBinding::new(
            channel,
            "connector".to_owned().try_into().unwrap(),
            external,
        ))),
    ] {
        store.mutate_board(BOARD, &manager, action).await?;
    }
    store
        .pull_watchers()
        .await?
        .register_with_sync(
            BOARD,
            &connector.access,
            Default::default(),
            0,
            None,
            vec![SyncRegistration {
                key: KEY.into(),
                platform: "slack".into(),
            }],
        )
        .await?;
    store
        .bind_gateway_location(&manager, integration(), location(), BOARD)
        .await?;
    Ok((manager, connector))
}

async fn import_teamless_root(
    store: &crate::Store,
    connector: &Caller,
    external_thread: &str,
) -> anyhow::Result<String> {
    let channel: ChannelPath = "support/slack".parse().unwrap();
    let profiled = Caller {
        profile: Some(format!("{KEY}:user:U0123")),
        ..connector.clone()
    };
    let thread = root_id(connector, external_thread)?;
    let command = ThreadCommand {
        can_write_locked: false,
        actor_is_workload: true,
        actor_profile: Some(ActorProfile {
            name: "U0123".into(),
            avatar: None,
            workflow_repository: None,
            workflow_repository_id: None,
        }),
        thread_id: thread.clone(),
        actor: profiled.actor(),
        idempotency_key: Some(format!("board.slack.import.{KEY}:teamless-root")),
        action: ThreadAction::ImportSlackRoot {
            channel: channel.as_str().into(),
            content: Content {
                markdown: "teamless root".into(),
                ..Default::default()
            },
            key: KEY.into(),
            origin: SlackImportOrigin {
                channel: format!("{KEY}:{CHANNEL}"),
                thread: external_thread.into(),
                message: ROOT_TS.into(),
            },
            no_sync: false,
        },
    };
    store
        .append_thread_recorded(BOARD, &command, None, Some(&command.actor))
        .await?;
    Ok(thread)
}

#[derive(Clone)]
struct TestIdentity {
    caller: Caller,
}

#[async_trait::async_trait]
impl GatewayIdentityResolver for TestIdentity {
    async fn resolve(&self, _binding: &GatewayStreamBinding, _board: &str) -> Result<Option<Caller>, GatewayFailure> {
        Ok(Some(self.caller.clone()))
    }
}

fn ingress_config() -> GatewayIngressConfig {
    GatewayIngressConfig {
        bindings: vec![GatewayStreamBinding {
            integration: integration(),
            stream_name: "SLACK_support".into(),
            subject_prefix: "slack-support".into(),
            consumer_name: "board-slack-support".into(),
            connector_workload_id: "connector".to_owned().try_into().unwrap(),
            ack_wait: Duration::from_secs(2),
            max_deliver: 3,
            nak_delay: Duration::from_millis(100),
            delivery_id_header: None,
            poison_retention: crate::gateway_ingress::DEFAULT_GATEWAY_POISON_RETENTION,
        }],
    }
}

async fn start_ingress(store: crate::Store, connector: Caller) -> anyhow::Result<GatewayIngressHandle> {
    GatewayIngress::new(
        store,
        ingress_config(),
        SlackTranslator::new(config()),
        SlackExecutor,
        TestIdentity { caller: connector },
    )
    .start()
    .await
}

async fn create_stream(js: &jetstream::Context) -> anyhow::Result<()> {
    js.get_or_create_stream(jetstream::stream::Config {
        name: "SLACK_support".into(),
        subjects: vec!["slack-support.>".into()],
        duplicate_window: Duration::from_secs(1),
        ..Default::default()
    })
    .await?;
    Ok(())
}

async fn publish(js: &jetstream::Context, event_type: &str, delivery_id: &str, payload: &[u8]) -> anyhow::Result<()> {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(async_nats::header::NATS_MESSAGE_ID, delivery_id);
    headers.insert("X-Slack-Event-Type", event_type);
    headers.insert("X-Slack-Team-Id", TEAM);
    headers.insert("X-Slack-Payload-Kind", "event");
    js.publish_with_headers(
        format!("slack-support.event.{event_type}"),
        headers,
        payload.to_vec().into(),
    )
    .await?
    .await?;
    Ok(())
}

async fn wait_for<F, Fut>(label: &str, mut condition: F) -> anyhow::Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    timeout(Duration::from_secs(10), async {
        while !condition().await {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for {label}"))?;
    Ok(())
}

async fn wait_for_root(store: &crate::Store, connector: &Caller) -> anyhow::Result<String> {
    let external = format!("{KEY}:{TEAM}:{CHANNEL}:{ROOT_TS}");
    timeout(Duration::from_secs(10), async {
        loop {
            if let Some((thread, _)) = store.find_connector_root(BOARD, connector, &external, None).await? {
                return Ok(thread);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

fn reaction_present(state: &ThreadState, message: &str, content: &str) -> bool {
    state
        .conversation()
        .reactions
        .iter()
        .find(|saved| saved.message_id == message)
        .and_then(|saved| saved.reactions.iter().find(|entry| entry.content == content))
        .and_then(|entry| entry.actors.as_option())
        .is_some_and(|actors| !actors.is_empty())
}

async fn last_sequence(js: &jetstream::Context) -> anyhow::Result<u64> {
    Ok(js
        .get_stream("BOARD_EVENTS")
        .await?
        .get_info()
        .await?
        .state
        .last_sequence)
}

#[tokio::test]
async fn executor_applies_an_edit_to_an_imported_root() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let ingress = start_ingress(store.clone(), connector.clone()).await?;
    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    let thread = wait_for_root(&store, &connector).await?;
    let delivery = delivery("message", include_bytes!("fixtures/message_changed.json"));
    let translated = SlackTranslator::new(config()).translate(&delivery).await?;
    let command = translated.into_iter().next().unwrap().command;
    let result = SlackExecutor
        .execute(
            command,
            GatewayCommandContext {
                store: &store,
                caller: &connector,
                integration: &integration(),
                delivery_id: &GatewayDeliveryId::new("Ev-edit").unwrap(),
                board: BOARD,
                location: &location(),
                command_index: 0,
                command_id: gateway_command_id(&integration(), &GatewayDeliveryId::new("Ev-edit").unwrap(), 0),
            },
        )
        .await;
    assert!(result.is_ok(), "{result:?}");
    let state = store.thread_state(BOARD, &thread).await?;
    assert_eq!(
        state.root().unwrap().content.as_option().unwrap().markdown,
        "edited text"
    );
    ingress.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn redelivery_after_the_duplicate_window_does_not_import_a_root_twice() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let ingress = start_ingress(store.clone(), connector.clone()).await?;

    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    let thread = wait_for_root(&store, &connector).await?;
    let state = store.thread_state(BOARD, &thread).await?;
    assert_eq!(state.messages().count(), 1);
    assert_eq!(
        state.root().unwrap().content.as_option().unwrap().markdown,
        "hello from Slack"
    );

    sleep(Duration::from_millis(1500)).await;
    let before = last_sequence(&js).await?;
    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);
    assert_eq!(store.thread_state(BOARD, &thread).await?.messages().count(), 1);
    ingress.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn redelivered_edits_reactions_and_deletes_do_not_append_twice() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let ingress = start_ingress(store.clone(), connector.clone()).await?;
    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    let thread = wait_for_root(&store, &connector).await?;
    let resolved = store
        .connector_claimed_channel_message(BOARD, &connector, KEY, &format!("{KEY}:{TEAM}:{CHANNEL}"), ROOT_TS)
        .await?;
    assert_eq!(resolved.as_ref().map(|(thread, _)| thread), Some(&thread));
    let root_message = resolved.unwrap().1;
    assert_eq!(
        store
            .thread_state(BOARD, &thread)
            .await?
            .message(&root_message)
            .and_then(|message| message.sync_import.as_option())
            .and_then(|metadata| metadata.origin.as_option())
            .and_then(|origin| origin.context.as_deref()),
        Some(ROOT_TS)
    );

    publish(
        &js,
        "message",
        "Ev-edit",
        include_bytes!("fixtures/message_changed.json"),
    )
    .await?;
    wait_for("edited text", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .ok()
            .and_then(|state| state.root().cloned())
            .and_then(|root| root.content.as_option().cloned())
            .is_some_and(|content| content.markdown == "edited text")
    })
    .await?;
    sleep(Duration::from_millis(1500)).await;
    let before = last_sequence(&js).await?;
    publish(
        &js,
        "message",
        "Ev-edit",
        include_bytes!("fixtures/message_changed.json"),
    )
    .await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);

    let mut stale: serde_json::Value = serde_json::from_slice(include_bytes!("fixtures/message_changed.json"))?;
    stale["event"]["message"]["text"] = "stale text".into();
    stale["event"]["message"]["edited"]["ts"] = "1730000001.000200".into();
    publish(&js, "message", "Ev-edit-stale", &serde_json::to_vec(&stale)?).await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);
    assert_eq!(
        store
            .thread_state(BOARD, &thread)
            .await?
            .root()
            .unwrap()
            .content
            .as_option()
            .unwrap()
            .markdown,
        "edited text"
    );

    publish(
        &js,
        "reaction_added",
        "Ev-react",
        include_bytes!("fixtures/reaction_added.json"),
    )
    .await?;
    let root_message = store.thread_state(BOARD, &thread).await?.root().unwrap().id.clone();
    wait_for("reaction added", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| reaction_present(&state, &root_message, "thumbs_up"))
    })
    .await?;
    sleep(Duration::from_millis(1500)).await;
    let before = last_sequence(&js).await?;
    publish(
        &js,
        "reaction_added",
        "Ev-react",
        include_bytes!("fixtures/reaction_added.json"),
    )
    .await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);

    publish(
        &js,
        "reaction_removed",
        "Ev-unreact",
        include_bytes!("fixtures/reaction_removed.json"),
    )
    .await?;
    wait_for("reaction removed", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| !reaction_present(&state, &root_message, "thumbs_up"))
    })
    .await?;
    sleep(Duration::from_millis(1500)).await;
    let before = last_sequence(&js).await?;
    publish(
        &js,
        "reaction_removed",
        "Ev-unreact",
        include_bytes!("fixtures/reaction_removed.json"),
    )
    .await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);

    publish(
        &js,
        "message",
        "Ev-delete",
        include_bytes!("fixtures/message_deleted.json"),
    )
    .await?;
    wait_for("message deleted", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| state.root().is_some_and(|root| root.is_deleted()))
    })
    .await?;
    sleep(Duration::from_millis(1500)).await;
    let before = last_sequence(&js).await?;
    publish(
        &js,
        "message",
        "Ev-delete",
        include_bytes!("fixtures/message_deleted.json"),
    )
    .await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);
    ingress.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn reaction_on_a_reply_resolves_through_the_channel_location_alias() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let ingress = start_ingress(store.clone(), connector.clone()).await?;
    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    let thread = wait_for_root(&store, &connector).await?;
    publish(
        &js,
        "message",
        "Ev-reply",
        include_bytes!("fixtures/message_reply.json"),
    )
    .await?;
    wait_for("reply imported", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| state.messages().count() == 2)
    })
    .await?;
    let reply = store
        .thread_state(BOARD, &thread)
        .await?
        .messages()
        .find(|message| {
            message
                .sync_import
                .as_option()
                .and_then(|metadata| metadata.origin.as_option())
                .is_some_and(|origin| origin.message() == REPLY_TS)
        })
        .unwrap()
        .id
        .clone();

    publish(
        &js,
        "reaction_added",
        "Ev-react-reply",
        include_bytes!("fixtures/reaction_reply.json"),
    )
    .await?;
    wait_for("reaction on reply", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| reaction_present(&state, &reply, "party"))
    })
    .await?;
    ingress.shutdown().await?;
    Ok(())
}

async fn execute_once(
    store: &crate::Store,
    connector: &Caller,
    event_type: &str,
    payload: &[u8],
    delivery_id: &str,
) -> Result<(), crate::gateway_ingress::GatewayCommandError> {
    let delivery = delivery(event_type, payload);
    let translated = SlackTranslator::new(config()).translate(&delivery).await.unwrap();
    let command = translated.into_iter().next().unwrap().command;
    let delivery_id = GatewayDeliveryId::new(delivery_id).unwrap();
    SlackExecutor
        .execute(
            command,
            GatewayCommandContext {
                store,
                caller: connector,
                integration: &integration(),
                delivery_id: &delivery_id,
                board: BOARD,
                location: &location(),
                command_index: 0,
                command_id: gateway_command_id(&integration(), &delivery_id, 0),
            },
        )
        .await
}

#[tokio::test]
async fn executor_rejects_a_reply_to_a_root_with_the_teamless_origin() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let teamless = format!("{KEY}:{CHANNEL}:{ROOT_TS}");
    let thread = import_teamless_root(&store, &connector, &teamless).await?;

    let result = execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message_reply.json"),
        "Ev-reply-teamless",
    )
    .await;

    assert!(
        matches!(&result, Err(crate::gateway_ingress::GatewayCommandError::Retry(error))
            if error.to_string() == "Slack reply root has not been imported"),
        "{result:?}"
    );
    assert_eq!(store.thread_state(BOARD, &thread).await?.messages().count(), 1);
    Ok(())
}

#[tokio::test]
async fn executor_rejects_an_edit_to_a_root_with_the_teamless_origin() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let teamless = format!("{KEY}:{CHANNEL}:{ROOT_TS}");
    let thread = import_teamless_root(&store, &connector, &teamless).await?;

    let result = execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message_changed.json"),
        "Ev-edit-teamless",
    )
    .await;

    assert!(
        matches!(&result, Err(crate::gateway_ingress::GatewayCommandError::Retry(error))
            if error.to_string() == "Slack target message has not been imported"),
        "{result:?}"
    );
    let root = store.thread_state(BOARD, &thread).await?.root().cloned().unwrap();
    assert_eq!(root.content.as_option().unwrap().markdown, "teamless root");
    Ok(())
}

#[tokio::test]
async fn executor_rejects_a_root_post_through_a_teamless_source_binding() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture_bound_to(&store, &format!("{KEY}:{CHANNEL}")).await?;

    let result = execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message.json"),
        "Ev-root-teamless",
    )
    .await;

    assert!(
        matches!(&result, Err(crate::gateway_ingress::GatewayCommandError::Retry(error))
            if error.to_string() == "Slack channel T0123/C0123 has no connector source binding"),
        "{result:?}"
    );
    let external = format!("{KEY}:{TEAM}:{CHANNEL}:{ROOT_TS}");
    assert!(
        store
            .find_connector_root(BOARD, &connector, &external, None)
            .await?
            .is_none()
    );
    let teamless = format!("{KEY}:{CHANNEL}:{ROOT_TS}");
    assert!(
        store
            .find_connector_root(BOARD, &connector, &teamless, None)
            .await?
            .is_none()
    );
    Ok(())
}
