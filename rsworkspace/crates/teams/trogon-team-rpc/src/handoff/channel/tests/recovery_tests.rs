use trogon_team::ChannelRecoveryId;
use trogon_team_nats::ChannelReadError;

use super::{
    Action, Actor, AppendStreamRequest, CHANNEL_HISTORY_LIMIT, ChannelError, ChannelEvent, ChannelPrincipal,
    ChannelStreamId, Channels, CommandPrincipal, Error, IdempotencyKey, JetStreamTestServer, Message, MessageId,
    MessagePosted, NonZeroU32, NonZeroU64, PrincipalId, PrincipalKind, Request, StreamAppend, StreamWritePrecondition,
    TENANT, TenantId, archived, count_unread_posts, envelope, history_until, principal, seed_history, stream,
    vault_payload_count, wire,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

async fn seed_full(channels: &Channels, stream: &ChannelStreamId, reader: &ChannelPrincipal) -> TestResult {
    let tip = CHANNEL_HISTORY_LIMIT.get();
    let mut events = history_until(tip - 2)?;
    for (revision, text) in [(tip - 1, "penultimate"), (tip, "final")] {
        let message_id = MessageId::new(text)?;
        let payload = channels.vault.seal(stream, reader, &message_id, text).await?;
        events.push(envelope(ChannelEvent::Posted(MessagePosted {
            scope: stream.scope().clone(),
            revision,
            message_id,
            sender: reader.clone(),
            payload,
            reply_to: None,
            mentions: vec![],
            dedup_key: IdempotencyKey::new(text)?,
        }))?);
    }
    seed_history(&channels.store, stream, &events).await
}

#[tokio::test]
async fn full_history_finishes_once_and_replacement_honors_departure() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let capacity = NonZeroU32::new(16_777_216).ok_or("capacity")?;
    let tenant = TenantId { value: TENANT.into() };
    let channels = Channels::open(js.clone(), &tenant, capacity, [7; 32]).await?;
    let stream = stream()?;
    let actor = Actor {
        principal: CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("ada")?),
        member: principal("ada")?,
    };
    let expected = CHANNEL_HISTORY_LIMIT;
    let tip = expected.get();
    seed_full(&channels, &stream, &actor.member).await?;
    let named = |action| Request::Named {
        stream: stream.clone(),
        action,
    };
    let read = async |host: &Channels, after| -> TestResult<wire::ReadChannelResponse> {
        Ok(wire::ReadChannelResponse::decode_from_slice(
            &host.execute(&actor, named(Action::Read(1, after))).await?,
        )?)
    };
    for (after, text) in [(tip - 2, "penultimate"), (tip - 1, "final")] {
        let page = read(&channels, Some(after)).await?;
        assert_eq!(page.recovery_available, Some(true));
        assert_eq!(page.posts.first().and_then(|p| p.text.as_deref()), Some(text));
    }
    assert!(
        channels
            .execute(&actor, named(Action::Advance(expected, tip - 1)))
            .await
            .is_err()
    );
    let finish = || channels.execute(&actor, named(Action::Advance(expected, tip)));
    let (one, two) = tokio::join!(finish(), finish());
    assert!(matches!(
        (one, two),
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    let page = read(&channels, None).await?;
    assert_eq!((page.revision, page.cursor), (Some(tip + 1), Some(tip)));
    assert!(page.posts.is_empty());
    let prior = NonZeroU64::new(tip - 1).ok_or("prior")?;
    let retry = || {
        named(Action::Post(
            prior,
            Box::new(wire::PostToChannelRequest {
                request_id: Some("final".into()),
                text: Some("final".into()),
                ..Default::default()
            }),
        ))
    };
    let receipt = wire::PostToChannelResponse::decode_from_slice(&channels.execute(&actor, retry()).await?)?;
    assert_eq!(receipt.revision, Some(tip));
    channels
        .execute(&actor, named(Action::Leave(expected.checked_add(1).ok_or("leave")?)))
        .await?;
    drop(channels);

    let replacement = Channels::open(js.clone(), &tenant, capacity, [7; 32]).await?;
    let page = read(&replacement, Some(tip - 2)).await?;
    assert_eq!(
        (page.joined, page.cursor, page.revision),
        (Some(false), None, Some(tip + 2))
    );
    assert!(page.posts.is_empty());
    assert!(matches!(replacement.execute(&actor, retry()).await, Err(Error::Denied)));
    let current = expected.checked_add(2).ok_or("archive")?;
    assert!(replacement.execute(&actor, named(Action::Join(current))).await.is_err());
    replacement.execute(&actor, named(Action::Archive(current))).await?;
    let store = &replacement.store;
    let (projected, events) = store.history(&stream).await?;
    assert!(projected.snapshot().archived);
    assert_eq!(projected.snapshot().revision, Some(tip + 3));
    assert_eq!(count_unread_posts(&projected, &actor.member)?, None);
    assert_eq!(events.len() as u64, tip);
    let base = store.frozen_history(&stream).await?;
    assert!(base.is_member(&actor.member));
    assert!(!base.snapshot().archived);
    assert_eq!(base.snapshot().revision, Some(tip));
    assert_eq!(vault_payload_count(&js).await?, 2);
    Ok(())
}

#[tokio::test]
async fn recovery_before_the_base_tip_blocks_disclosure_and_writes() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let channels = Channels::open(
        broker.jetstream().await,
        &TenantId { value: TENANT.into() },
        NonZeroU32::new(16_777_216).ok_or("capacity")?,
        [7; 32],
    )
    .await?;
    let stream = stream()?;
    let store = &channels.store;
    assert!(matches!(
        store.frozen_history(&stream).await,
        Err(ChannelReadError::NotFrozen)
    ));
    // An event on the recovery subject before the last original event must
    // be rejected by physical sequence, even before decoding its payload.
    store
        .append_stream(AppendStreamRequest {
            stream_id: &ChannelRecoveryId::new(stream.clone()),
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![envelope(archived(CHANNEL_HISTORY_LIMIT.get() + 1)?)?],
        })
        .await?;
    seed_full(&channels, &stream, &principal("ada")?).await?;
    for result in [
        store.history(&stream).await.map(|(state, _)| state),
        store.frozen_history(&stream).await,
    ] {
        assert!(matches!(
            result,
            Err(ChannelReadError::Channel(ChannelError::WrongStream))
        ));
    }
    Ok(())
}
