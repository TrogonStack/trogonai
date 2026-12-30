mod recovery_tests;

use std::num::{NonZeroU32, NonZeroU64};

use buffa::Message;
use futures::StreamExt as _;
use trogon_decider_runtime::{
    AppendStreamRequest, CommandPrincipal, Event, EventEncode, EventType, Headers, PrincipalId, PrincipalKind,
    StreamAppend, StreamWritePrecondition,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::{
    CHANNEL_HISTORY_LIMIT, ChannelArchived, ChannelCreated, ChannelError, ChannelEvent, ChannelPrincipal, ChannelScope,
    ChannelState, ChannelStreamId, IdempotencyKey, MemberJoined, MemberLeft, MessageId, MessagePosted, PostToChannel,
    ReaderCursorAdvanced, SealedPayloadRef,
};
use trogon_team_nats::{ChannelJetStreamStore, ChannelStoreConfig};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams::{self as wire, TenantId};

use super::commands::count_unread_posts;
use super::page::{PageMode, parse_page, take_page};
use super::request::{Action, Request};
use super::{Actor, Channels};

#[test]
fn rejects_after_without_page_size_and_invalid_bounds() {
    assert!(matches!(
        parse_page("tenant", "project", "team", None, Some("channel-a".into())),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(
        parse_page("tenant", "project", "team", Some(0), None),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(
        parse_page("tenant", "project", "team", Some(129), None),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(
        parse_page("tenant", "project", "team", Some(1), Some(" ".into())),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(
        parse_page("tenant", "project", "team", Some(1), Some("a\nb".into())),
        Err(Error::InvalidInput)
    ));
}

#[test]
fn bounded_pages_continue_only_when_more_ids_remain() -> Result<(), Error> {
    assert!(matches!(
        parse_page("tenant", "project", "team", None, None)?,
        PageMode::Legacy
    ));
    let first = take_page(vec!["a".into(), "c".into(), "e".into()], 2);
    assert_eq!(first.channel_ids, ["a", "c"]);
    assert_eq!(first.next_after_channel_id.as_deref(), Some("c"));
    let last = take_page(vec!["e".into()], 2);
    assert_eq!(last.channel_ids, ["e"]);
    assert!(last.next_after_channel_id.is_none());
    let end = take_page(Vec::new(), 1);
    assert!(end.channel_ids.is_empty());
    assert!(end.next_after_channel_id.is_none());
    let exact = take_page(vec!["a".into(), "b".into()], 2);
    assert_eq!(exact.channel_ids, ["a", "b"]);
    assert!(exact.next_after_channel_id.is_none());
    Ok(())
}

const TENANT: &str = "vaulttenant";
/// Two unread members need 2 leaves + 2 catch-ups + 1 open-archive slot.
const TWO_READER_EXIT_RESERVE: u64 = 5;

fn created() -> Result<ChannelEvent, ChannelError> {
    Ok(ChannelEvent::Created(ChannelCreated {
        scope: scope()?,
        revision: 1,
    }))
}

fn joined(name: &str, revision: u64) -> Result<ChannelEvent, ChannelError> {
    Ok(ChannelEvent::Joined(MemberJoined {
        scope: scope()?,
        revision,
        principal: principal(name)?,
    }))
}

fn left(name: &str, revision: u64) -> Result<ChannelEvent, ChannelError> {
    Ok(ChannelEvent::Left(MemberLeft {
        scope: scope()?,
        revision,
        principal: principal(name)?,
    }))
}

fn posted(name: &str, message: &str, revision: u64) -> Result<ChannelEvent, ChannelError> {
    Ok(ChannelEvent::Posted(MessagePosted {
        scope: scope()?,
        revision,
        message_id: MessageId::new(message)?,
        sender: principal(name)?,
        payload: payload(revision as u8)?,
        reply_to: None,
        mentions: vec![],
        dedup_key: IdempotencyKey::new(format!("dedup-{message}"))?,
    }))
}

fn cursor_advanced(name: &str, revision: u64, cursor: u64) -> Result<ChannelEvent, ChannelError> {
    Ok(ChannelEvent::CursorAdvanced(ReaderCursorAdvanced {
        scope: scope()?,
        revision,
        principal: principal(name)?,
        cursor,
    }))
}

fn archived(revision: u64) -> Result<ChannelEvent, ChannelError> {
    Ok(ChannelEvent::Archived(ChannelArchived {
        scope: scope()?,
        revision,
    }))
}

#[test]
fn unread_count_tracks_visible_posts_past_cursor_and_rejoin() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut events = vec![
        created()?,
        joined("ada", 2)?,
        joined("sol", 3)?,
        posted("ada", "own", 4)?,
        posted("sol", "peer", 5)?,
        cursor_advanced("ada", 6, 4)?,
    ];
    let mid = ChannelState::replay(&stream()?, &events)?;
    // Cursor stopped after "own"; "peer" is still unread. Own posts count, and
    // join/leave/cursor revisions themselves never do.
    assert_eq!(count_unread_posts(&mid, &principal("ada")?)?, Some(1));
    assert_eq!(count_unread_posts(&mid, &principal("sol")?)?, Some(2));
    assert_eq!(count_unread_posts(&mid, &principal("kit")?)?, None);

    events.extend([
        left("ada", 7)?,
        posted("sol", "while-away", 8)?,
        joined("ada", 9)?,
        posted("sol", "after-rejoin", 10)?,
        posted("ada", "own-again", 11)?,
        cursor_advanced("sol", 12, 11)?,
    ]);
    let state = ChannelState::replay(&stream()?, &events)?;
    // After leave/rejoin, only posts under the current join remain.
    assert_eq!(count_unread_posts(&state, &principal("ada")?)?, Some(2));
    assert_eq!(count_unread_posts(&state, &principal("sol")?)?, Some(0));
    assert_eq!(count_unread_posts(&state, &principal("kit")?)?, None);
    Ok(())
}

#[test]
fn unread_count_keeps_archived_members_and_fails_closed_on_broken_cursor()
-> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let events = [created()?, joined("ada", 2)?, posted("ada", "tip", 3)?, archived(4)?];
    let archived_state = ChannelState::replay(&stream()?, &events)?;
    assert_eq!(count_unread_posts(&archived_state, &principal("ada")?)?, Some(1));
    assert_eq!(count_unread_posts(&archived_state, &principal("sol")?)?, None);

    let reader = principal("ada")?;
    for cursor in [None, Some(1), Some(5)] {
        let mut broken = archived_state.snapshot().clone();
        broken.cursors.clear();
        if let Some(value) = cursor {
            broken.cursors.insert(reader.clone(), value);
        }
        assert!(matches!(
            count_unread_posts(&ChannelState::from(broken), &reader),
            Err(Error::InvalidHistory)
        ));
    }
    Ok(())
}

fn scope() -> Result<ChannelScope, ChannelError> {
    ChannelScope::new(TENANT, "shop", "checkout", "reviews")
}

fn stream() -> Result<ChannelStreamId, ChannelError> {
    ChannelStreamId::try_from(scope()?)
}

fn principal(name: &str) -> Result<ChannelPrincipal, ChannelError> {
    ChannelPrincipal::new(name)
}

fn payload(tag: u8) -> Result<SealedPayloadRef, ChannelError> {
    SealedPayloadRef::new(format!("claims/{tag}"), [tag; 32])
}

fn envelope(event: ChannelEvent) -> Result<Event, Box<dyn std::error::Error + Send + Sync>> {
    Ok(Event {
        id: format!("{:032x}", event.revision()).parse()?,
        r#type: event.event_type()?.to_owned(),
        content: event.encode()?,
        headers: Headers::empty(),
    })
}

fn history_until(revision: u64) -> Result<Vec<Event>, Box<dyn std::error::Error + Send + Sync>> {
    let scope = scope()?;
    let mut events = Vec::with_capacity(revision as usize);
    events.push(envelope(ChannelEvent::Created(ChannelCreated {
        scope: scope.clone(),
        revision: 1,
    }))?);
    if revision == 1 {
        return Ok(events);
    }
    events.push(envelope(ChannelEvent::Joined(MemberJoined {
        scope: scope.clone(),
        revision: 2,
        principal: principal("ada")?,
    }))?);
    if revision == 2 {
        return Ok(events);
    }
    events.push(envelope(ChannelEvent::Joined(MemberJoined {
        scope: scope.clone(),
        revision: 3,
        principal: principal("sol")?,
    }))?);
    for rev in 4..=revision {
        events.push(envelope(ChannelEvent::Posted(MessagePosted {
            scope: scope.clone(),
            revision: rev,
            message_id: MessageId::new(format!("m{rev}"))?,
            sender: principal("ada")?,
            payload: payload((rev as u8).wrapping_add(1))?,
            reply_to: None,
            mentions: vec![],
            dedup_key: IdempotencyKey::new(format!("dedup-m{rev}"))?,
        }))?);
    }
    Ok(events)
}

async fn vault_payload_count(
    js: &async_nats::jetstream::Context,
) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
    let bucket = js.get_key_value(&format!("CHANNEL_VAULT_{TENANT}")).await?;
    let mut keys = bucket.keys().await?;
    let mut count = 0usize;
    while let Some(key) = keys.next().await.transpose()? {
        if key.starts_with("payload.") {
            count += 1;
        }
    }
    Ok(count)
}

async fn seed_history(
    store: &ChannelJetStreamStore,
    stream: &ChannelStreamId,
    history: &[Event],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut precondition = StreamWritePrecondition::NoStream;
    for chunk in history.chunks(256) {
        let result = store
            .append_stream(AppendStreamRequest {
                stream_id: stream,
                stream_write_precondition: precondition,
                events: chunk.to_vec(),
            })
            .await?;
        precondition = StreamWritePrecondition::At(result.stream_position);
    }
    Ok(())
}

#[tokio::test]
async fn capacity_limited_post_does_not_write_vault_content() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let capacity = NonZeroU32::new(16_777_216).ok_or("capacity")?;
    let tenant = TenantId { value: TENANT.into() };
    let channels = Channels::open(js.clone(), &tenant, capacity, [7; 32]).await?;
    let store = ChannelJetStreamStore::open(js.clone(), &ChannelStoreConfig::new(tenant, capacity)?).await?;
    let stream = stream()?;
    let last_post_rev = CHANNEL_HISTORY_LIMIT.get() - TWO_READER_EXIT_RESERVE;
    let expected = NonZeroU64::new(last_post_rev).ok_or("history tip must be non-zero")?;
    let low_tip = last_post_rev - 1;
    seed_history(&store, &stream, &history_until(low_tip)?).await?;
    let actor = Actor {
        principal: CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("ada")?),
        member: principal("ada")?,
    };
    // Read only beyond the seeded events. The final post uses the real vault.
    let page = async || -> Result<wire::ReadChannelResponse, Box<dyn std::error::Error + Send + Sync>> {
        let request = Request::Named {
            stream: stream.clone(),
            action: Action::Read(1, Some(low_tip)),
        };
        Ok(wire::ReadChannelResponse::decode_from_slice(
            &channels.execute(&actor, request).await?,
        )?)
    };
    assert_eq!(page().await?.post_capacity, Some(wire::ChannelPostCapacity::Low.into()));
    assert_eq!(vault_payload_count(&js).await?, 0);
    let last = NonZeroU64::new(low_tip).ok_or("expected a nonempty channel")?;
    let final_post = || Request::Named {
        stream: stream.clone(),
        action: Action::Post(
            last,
            Box::new(wire::PostToChannelRequest {
                request_id: Some("capacity-final".into()),
                text: Some("last admitted post".into()),
                expected_revision: Some(low_tip),
                ..Default::default()
            }),
        ),
    };
    let receipt = channels.execute(&actor, final_post()).await?;
    let exhausted = page().await?;
    assert_eq!(exhausted.revision, Some(last_post_rev));
    assert_eq!(
        exhausted.post_capacity,
        Some(wire::ChannelPostCapacity::Exhausted.into())
    );
    assert_eq!(
        exhausted.posts.first().and_then(|post| post.text.as_deref()),
        Some("last admitted post")
    );
    assert_eq!(channels.execute(&actor, final_post()).await?, receipt);
    let state = store.history(&stream).await?.0;
    assert_eq!(
        PostToChannel::admit(&state, &stream, expected),
        Err(ChannelError::HistoryLimit)
    );
    assert_eq!(vault_payload_count(&js).await?, 1);

    let request = Request::Named {
        stream: stream.clone(),
        action: Action::Post(
            expected,
            Box::new(wire::PostToChannelRequest {
                request_id: Some("crowding".into()),
                text: Some("should not seal".into()),
                expected_revision: Some(last_post_rev),
                ..Default::default()
            }),
        ),
    };
    assert!(matches!(
        channels.execute(&actor, request).await,
        Err(Error::HistoryLimit)
    ));
    assert_eq!(vault_payload_count(&js).await?, 1);

    let successor = ChannelStreamId::try_from(ChannelScope {
        channel_id: "next".into(),
        ..stream.scope().clone()
    })?;
    channels
        .execute(
            &actor,
            Request::Named {
                stream: successor,
                action: Action::Create,
            },
        )
        .await?;
    let prepared = wire::PrepareChannelRotationResponse::decode_from_slice(
        &channels
            .execute(
                &actor,
                Request::Named {
                    stream: stream.clone(),
                    action: Action::PrepareRotation {
                        expected,
                        successor_id: "next".into(),
                    },
                },
            )
            .await?,
    )?;
    assert_eq!(
        (prepared.revision, prepared.successor_revision),
        (Some(last_post_rev), Some(1))
    );
    let still_exhausted = page().await?;
    assert_eq!(still_exhausted.revision, Some(last_post_rev));
    assert_eq!(still_exhausted.archived, Some(false));
    assert!(still_exhausted.successor_channel_id.is_none());
    assert_eq!(
        still_exhausted.post_capacity,
        Some(wire::ChannelPostCapacity::Exhausted.into())
    );
    assert_eq!(still_exhausted.posts, exhausted.posts);
    assert_eq!(channels.execute(&actor, final_post()).await?, receipt);
    let successor_revision =
        NonZeroU64::new(prepared.successor_revision.ok_or("successor revision")?).ok_or("successor revision")?;
    channels
        .execute(
            &actor,
            Request::Named {
                stream: stream.clone(),
                action: Action::Rotate {
                    expected,
                    successor_id: "next".into(),
                    successor_revision,
                },
            },
        )
        .await?;
    let archived = page().await?;
    assert_eq!(archived.successor_channel_id.as_deref(), Some("next"));
    assert_eq!(archived.archived, Some(true));
    assert_eq!(archived.posts, exhausted.posts);
    assert_eq!(channels.execute(&actor, final_post()).await?, receipt);
    let mut revision = last_post_rev + 1;
    let other = Actor {
        principal: CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("sol")?),
        member: principal("sol")?,
    };
    for reader in [&actor, &other] {
        for action in [
            Action::Advance(NonZeroU64::new(revision).ok_or("cursor revision")?, last_post_rev),
            Action::Leave(NonZeroU64::new(revision + 1).ok_or("leave revision")?),
        ] {
            channels
                .execute(
                    reader,
                    Request::Named {
                        stream: stream.clone(),
                        action,
                    },
                )
                .await?;
            revision += 1;
        }
    }
    let final_state = store.history(&stream).await?.0;
    assert_eq!(final_state.snapshot().revision, Some(CHANNEL_HISTORY_LIMIT.get()));
    assert!(final_state.snapshot().members.is_empty());
    assert_eq!(final_state.successor_channel_id(), Some("next"));
    assert_eq!(vault_payload_count(&js).await?, 1);
    Ok(())
}
