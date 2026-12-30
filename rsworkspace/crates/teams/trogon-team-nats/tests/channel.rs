#![allow(clippy::unwrap_used)]

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;

use async_nats::HeaderMap;
use async_nats::header::NATS_MESSAGE_ID;
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_decider_runtime::CommandExecution;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::{
    AdvanceReaderCursor, ChannelPrincipal, ChannelScope, ChannelStreamId, CreateChannel, IdempotencyKey, JoinChannel,
    LeaveChannel, MessageId, PostToChannel, SealedPayloadRef,
};
use trogon_team_nats::{ChannelJetStreamStore, ChannelListError, ChannelStoreConfig};
use trogonai_proto::teams::TenantId;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn tenant() -> TenantId {
    TenantId { value: "tenant".into() }
}

fn stream() -> ChannelStreamId {
    ChannelStreamId::try_from(ChannelScope::new("tenant", "shop", "checkout", "reviews").unwrap()).unwrap()
}

fn channel(project: &str, team: &str, channel: &str) -> ChannelStreamId {
    ChannelStreamId::try_from(ChannelScope::new("tenant", project, team, channel).unwrap()).unwrap()
}

async fn create(store: &ChannelJetStreamStore, stream: ChannelStreamId) -> TestResult {
    CommandExecution::new(store, &CreateChannel::new(stream))
        .execute()
        .await?;
    Ok(())
}

fn principal(name: &str) -> ChannelPrincipal {
    ChannelPrincipal::new(name).unwrap()
}

fn payload(tag: u8) -> SealedPayloadRef {
    SealedPayloadRef::new(format!("sealed/{tag}"), [tag; 32]).unwrap()
}

fn config() -> TestResult<ChannelStoreConfig> {
    Ok(ChannelStoreConfig::new(
        tenant(),
        NonZeroU32::new(1_048_576).ok_or("budget")?,
    )?)
}

async fn open(broker: &JetStreamTestServer) -> TestResult<ChannelJetStreamStore> {
    Ok(ChannelJetStreamStore::open(broker.jetstream().await, &config()?).await?)
}

#[tokio::test]
async fn concurrent_posts_serialize_and_restart_preserves_cursors() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let store = open(&broker).await?;
    let channel = stream();
    CommandExecution::new(&store, &CreateChannel::new(channel.clone()))
        .execute()
        .await?;
    CommandExecution::new(
        &store,
        &JoinChannel::new(channel.clone(), NonZeroU64::MIN, principal("ada")),
    )
    .execute()
    .await?;
    CommandExecution::new(
        &store,
        &JoinChannel::new(channel.clone(), NonZeroU64::new(2).unwrap(), principal("sol")),
    )
    .execute()
    .await?;

    let left = store.clone();
    let right = store.clone();
    let channel_left = channel.clone();
    let channel_right = channel.clone();
    let (a, b) = tokio::join!(
        async move {
            CommandExecution::new(
                &left,
                &PostToChannel::new(
                    channel_left,
                    NonZeroU64::new(3).unwrap(),
                    principal("ada"),
                    MessageId::new("m-ada").unwrap(),
                    IdempotencyKey::new("k-ada").unwrap(),
                    payload(1),
                    None,
                    vec![],
                ),
            )
            .execute()
            .await
        },
        async move {
            CommandExecution::new(
                &right,
                &PostToChannel::new(
                    channel_right,
                    NonZeroU64::new(3).unwrap(),
                    principal("sol"),
                    MessageId::new("m-sol").unwrap(),
                    IdempotencyKey::new("k-sol").unwrap(),
                    payload(2),
                    None,
                    vec![],
                ),
            )
            .execute()
            .await
        }
    );
    let wins = match (a.is_ok(), b.is_ok()) {
        (true, false) | (false, true) => 1,
        (true, true) => 2,
        (false, false) => 0,
    };
    assert_eq!(wins, 1, "exactly one concurrent writer must commit at the shared tip");
    let loser_revision = NonZeroU64::new(4).unwrap();
    if a.is_err() {
        CommandExecution::new(
            &store,
            &PostToChannel::new(
                channel.clone(),
                loser_revision,
                principal("ada"),
                MessageId::new("m-ada").unwrap(),
                IdempotencyKey::new("k-ada").unwrap(),
                payload(1),
                None,
                vec![],
            ),
        )
        .execute()
        .await?;
    } else {
        CommandExecution::new(
            &store,
            &PostToChannel::new(
                channel.clone(),
                loser_revision,
                principal("sol"),
                MessageId::new("m-sol").unwrap(),
                IdempotencyKey::new("k-sol").unwrap(),
                payload(2),
                None,
                vec![],
            ),
        )
        .execute()
        .await?;
    }

    CommandExecution::new(
        &store,
        &AdvanceReaderCursor::new(channel.clone(), NonZeroU64::new(5).unwrap(), principal("ada"), 5),
    )
    .execute()
    .await?;
    drop(store);

    let reopened = open(&broker).await?;
    let page = reopened
        .read_visible(&channel, &principal("ada"), NonZeroU64::new(16).unwrap())
        .await?;
    assert!(page.posts.is_empty(), "cursor advanced through the tip hides posts");
    assert_eq!(page.cursor, 5);
    assert_eq!(page.revision, 6);
    let other = reopened
        .read_visible(&channel, &principal("sol"), NonZeroU64::MIN)
        .await?;
    assert_eq!(other.posts.len(), 1);
    assert_eq!((other.cursor, other.posts[0].revision), (3, 4));
    let next = reopened
        .read_visible_after(
            &channel,
            &principal("sol"),
            Some(other.posts[0].revision),
            NonZeroU64::MIN,
        )
        .await?;
    assert_eq!(next.posts.len(), 1);
    assert_eq!((next.cursor, next.revision, next.posts[0].revision), (3, 6, 5));
    let stale = reopened
        .read_visible_after(&channel, &principal("ada"), Some(3), NonZeroU64::MIN)
        .await?;
    assert!(stale.posts.is_empty());
    assert_eq!(stale.cursor, 5);
    Ok(())
}

#[tokio::test]
async fn rejoin_never_sees_pre_join_or_absence_gap() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let store = Arc::new(open(&broker).await?);
    let channel = stream();
    CommandExecution::new(store.as_ref(), &CreateChannel::new(channel.clone()))
        .execute()
        .await?;
    CommandExecution::new(
        store.as_ref(),
        &JoinChannel::new(channel.clone(), NonZeroU64::MIN, principal("ada")),
    )
    .execute()
    .await?;
    CommandExecution::new(
        store.as_ref(),
        &JoinChannel::new(channel.clone(), NonZeroU64::new(2).unwrap(), principal("sol")),
    )
    .execute()
    .await?;
    CommandExecution::new(
        store.as_ref(),
        &PostToChannel::new(
            channel.clone(),
            NonZeroU64::new(3).unwrap(),
            principal("sol"),
            MessageId::new("before-leave").unwrap(),
            IdempotencyKey::new("k-before").unwrap(),
            payload(3),
            None,
            vec![],
        ),
    )
    .execute()
    .await?;
    CommandExecution::new(
        store.as_ref(),
        &LeaveChannel::new(channel.clone(), NonZeroU64::new(4).unwrap(), principal("ada")),
    )
    .execute()
    .await?;
    CommandExecution::new(
        store.as_ref(),
        &PostToChannel::new(
            channel.clone(),
            NonZeroU64::new(5).unwrap(),
            principal("sol"),
            MessageId::new("during-absence").unwrap(),
            IdempotencyKey::new("k-gap").unwrap(),
            payload(4),
            None,
            vec![],
        ),
    )
    .execute()
    .await?;
    CommandExecution::new(
        store.as_ref(),
        &JoinChannel::new(channel.clone(), NonZeroU64::new(6).unwrap(), principal("ada")),
    )
    .execute()
    .await?;
    CommandExecution::new(
        store.as_ref(),
        &PostToChannel::new(
            channel.clone(),
            NonZeroU64::new(7).unwrap(),
            principal("sol"),
            MessageId::new("after-rejoin").unwrap(),
            IdempotencyKey::new("k-after").unwrap(),
            payload(5),
            Some(MessageId::new("during-absence")?),
            vec![principal("ada")],
        ),
    )
    .execute()
    .await?;
    drop(store);

    let reopened = open(&broker).await?;
    let page = reopened
        .read_visible(&channel, &principal("ada"), NonZeroU64::new(16).unwrap())
        .await?;
    assert_eq!(
        page.posts
            .iter()
            .map(|post| post.message_id.as_str())
            .collect::<Vec<_>>(),
        ["after-rejoin"]
    );
    assert_eq!(page.posts[0].sender.as_str(), "sol");
    assert_eq!(page.posts[0].mentions, [principal("ada")]);
    assert_eq!(page.posts[0].reply_to, None);
    let resumed = reopened
        .read_visible_after(&channel, &principal("ada"), Some(4), NonZeroU64::MIN)
        .await?;
    assert_eq!(resumed, page);
    let author = reopened
        .read_visible_after(&channel, &principal("sol"), Some(6), NonZeroU64::MIN)
        .await?;
    assert_eq!(author.posts.len(), 1);
    assert_eq!(author.posts[0].reply_to, Some(MessageId::new("during-absence")?));
    Ok(())
}

#[tokio::test]
async fn page_size_never_limits_membership_replay() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let store = open(&broker).await?;
    let channel = stream();
    let reader = principal("ada");
    CommandExecution::new(&store, &CreateChannel::new(channel.clone()))
        .execute()
        .await?;
    CommandExecution::new(
        &store,
        &JoinChannel::new(channel.clone(), NonZeroU64::MIN, reader.clone()),
    )
    .execute()
    .await?;
    for revision in 2..67 {
        let post = PostToChannel::new(
            channel.clone(),
            NonZeroU64::new(revision).unwrap(),
            reader.clone(),
            MessageId::new(format!("message-{revision}"))?,
            IdempotencyKey::new(format!("key-{revision}"))?,
            payload(revision as u8),
            None,
            vec![],
        );
        CommandExecution::new(&store, &post).execute().await?;
    }
    let first = store.read_visible(&channel, &reader, NonZeroU64::MIN).await?;
    assert_eq!((first.revision, first.posts.len()), (67, 1));
    let mut after = first.posts[0].revision;
    let reopened = open(&broker).await?;
    for expected in [16, 16, 16, 16, 0] {
        let page = reopened
            .read_visible_after(&channel, &reader, Some(after), NonZeroU64::new(16).unwrap())
            .await?;
        assert_eq!((page.cursor, page.revision, page.posts.len()), (2, 67, expected));
        for post in page.posts {
            after += 1;
            assert_eq!(post.revision, after);
        }
    }
    assert_eq!(after, 67);
    CommandExecution::new(
        &store,
        &LeaveChannel::new(channel.clone(), NonZeroU64::new(67).unwrap(), reader.clone()),
    )
    .execute()
    .await?;
    assert!(matches!(
        store.read_visible(&channel, &reader, NonZeroU64::MIN).await,
        Err(trogon_team_nats::ChannelReadError::Channel(
            trogon_team::ChannelError::NotMember
        ))
    ));
    assert!(matches!(
        reopened
            .read_visible_after(&channel, &reader, Some(after), NonZeroU64::MIN)
            .await,
        Err(trogon_team_nats::ChannelReadError::Channel(
            trogon_team::ChannelError::NotMember
        ))
    ));
    Ok(())
}

#[tokio::test]
async fn list_channels_scopes_pages_and_survives_host_reopen() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let store = open(&broker).await?;
    assert!(store.list_channels("shop", "checkout", None, 8).await?.is_empty());

    create(&store, channel("shop", "checkout", "zeta")).await?;
    create(&store, channel("shop", "checkout", "alpha")).await?;
    create(&store, channel("shop", "checkout", "mu")).await?;
    create(&store, channel("shop", "ops", "noise")).await?;
    create(&store, channel("other", "checkout", "noise")).await?;
    CommandExecution::new(
        &store,
        &JoinChannel::new(channel("shop", "checkout", "alpha"), NonZeroU64::MIN, principal("ada")),
    )
    .execute()
    .await?;
    CommandExecution::new(
        &store,
        &PostToChannel::new(
            channel("shop", "checkout", "alpha"),
            NonZeroU64::new(2).unwrap(),
            principal("ada"),
            MessageId::new("secret").unwrap(),
            IdempotencyKey::new("k-secret").unwrap(),
            payload(9),
            None,
            vec![],
        ),
    )
    .execute()
    .await?;
    drop(store);

    let reopened = open(&broker).await?;
    let listed = reopened.list_channels("shop", "checkout", None, 8).await?;
    assert_eq!(listed, ["alpha", "mu", "zeta"]);
    assert_eq!(
        reopened.list_channels("shop", "checkout", Some("alpha"), 8).await?,
        ["mu", "zeta"]
    );
    assert_eq!(
        reopened.list_channels("shop", "checkout", Some("mu"), 8).await?,
        ["zeta"]
    );
    assert!(
        reopened
            .list_channels("shop", "checkout", Some("zeta"), 8)
            .await?
            .is_empty()
    );
    assert_eq!(reopened.list_channels("shop", "ops", None, 8).await?, ["noise"]);
    assert!(matches!(
        reopened.list_channels("shop", "checkout", None, 2).await,
        Err(ChannelListError::Overflow)
    ));
    Ok(())
}

#[tokio::test]
async fn discovery_rejects_aliases_of_canonical_channel_subjects() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let store = open(&broker).await?;
    create(&store, channel("shop", "checkout", "zeta")).await?;
    let alias = format!(
        "{}.teams.v1.channel.{}.{}.{}.events",
        hex::encode(tenant().value),
        hex::encode("shop"),
        hex::encode("checkout"),
        hex::encode_upper("zeta"),
    );
    broker.jetstream().await.publish(alias, "invalid".into()).await?.await?;
    assert!(matches!(
        store.list_channels("shop", "checkout", None, 8).await,
        Err(ChannelListError::Subject)
    ));
    Ok(())
}

#[tokio::test]
async fn discovery_ignores_recovery_subject_tokens() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let store = open(&broker).await?;
    create(&store, channel("shop", "checkout", "zeta")).await?;
    let recovery = format!(
        "{}.teams.v1.channel.r{}.{}.{}.events",
        hex::encode(tenant().value),
        hex::encode("shop"),
        hex::encode("checkout"),
        hex::encode("zeta"),
    );
    let mut headers = HeaderMap::new();
    headers.insert(NATS_MESSAGE_ID, Uuid::now_v7().to_string());
    headers.insert(TROGON_EVENT_TYPE, "trogonai.teams.channel.v1.ChannelArchived");
    broker
        .jetstream()
        .await
        .publish_with_headers(recovery, headers, "{}".into())
        .await?
        .await?;
    assert_eq!(store.list_channels("shop", "checkout", None, 8).await?, ["zeta"]);
    Ok(())
}

#[tokio::test]
async fn rotation_states_uses_jetstream_creation_order_not_lexical_ids() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let store = open(&broker).await?;
    let earlier = channel("shop", "checkout", "zeta");
    let later = channel("shop", "checkout", "alpha");
    let noise = channel("shop", "checkout", "mu");
    let other_team = channel("shop", "ops", "alpha");
    let other_project = channel("other", "checkout", "alpha");
    let missing = channel("shop", "checkout", "missing");

    create(&store, earlier.clone()).await?;
    CommandExecution::new(
        &store,
        &JoinChannel::new(earlier.clone(), NonZeroU64::MIN, principal("ada")),
    )
    .execute()
    .await?;
    create(&store, noise.clone()).await?;
    CommandExecution::new(
        &store,
        &PostToChannel::new(
            earlier.clone(),
            NonZeroU64::new(2).unwrap(),
            principal("ada"),
            MessageId::new("interleaved").unwrap(),
            IdempotencyKey::new("k-interleaved").unwrap(),
            payload(7),
            None,
            vec![],
        ),
    )
    .execute()
    .await?;
    create(&store, later.clone()).await?;
    create(&store, other_team.clone()).await?;
    create(&store, other_project.clone()).await?;

    let (source, target) = store
        .rotation_states(&earlier, &later)
        .await?
        .ok_or("expected ordered channels")?;
    assert_eq!(source.snapshot().scope.as_ref(), Some(earlier.scope()));
    assert_eq!(source.snapshot().revision, Some(3));
    assert_eq!(target.snapshot().scope.as_ref(), Some(later.scope()));
    assert_eq!(target.snapshot().revision, Some(1));
    assert!(store.rotation_states(&later, &earlier).await?.is_none());
    assert!(store.rotation_states(&earlier, &earlier).await?.is_none());
    assert!(store.rotation_states(&earlier, &missing).await?.is_none());
    assert!(store.rotation_states(&missing, &later).await?.is_none());
    assert!(store.rotation_states(&earlier, &other_team).await?.is_none());
    assert!(store.rotation_states(&earlier, &other_project).await?.is_none());
    assert!(store.rotation_states(&noise, &later).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn rotation_states_preserves_corrupt_history_errors() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let store = open(&broker).await?;
    let source = channel("shop", "checkout", "zeta");
    let successor = channel("shop", "checkout", "alpha");
    create(&store, source.clone()).await?;
    create(&store, successor.clone()).await?;
    let subject = format!(
        "{}.teams.v1.channel.{}.{}.{}.events",
        hex::encode(tenant().value),
        hex::encode("shop"),
        hex::encode("checkout"),
        hex::encode("alpha"),
    );
    let mut headers = HeaderMap::new();
    headers.insert(NATS_MESSAGE_ID, Uuid::now_v7().to_string());
    headers.insert(TROGON_EVENT_TYPE, "trogonai.teams.channel.v1.ChannelCreated");
    broker
        .jetstream()
        .await
        .publish_with_headers(subject, headers, "{".into())
        .await?
        .await?;
    assert!(matches!(
        store.rotation_states(&source, &successor).await,
        Err(trogon_team_nats::ChannelReadError::Channel(
            trogon_team::ChannelError::CorruptPayload
        ))
    ));
    Ok(())
}
