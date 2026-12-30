use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use trogon_decider_runtime::{AppendStreamRequest, ReadFrom, ReadStreamRequest, StreamAppend, StreamRead};
use trogon_peer::{MessageId, PeerId};
use trogon_peer_service::{
    ContentBinding, ContentSeal, HistoryError, MAX_HISTORY_EVENTS, MessageText, PeerAccess, PeerApplication,
    PeerApplicationError, PeerPortError, PeerService, WorkLimit,
};
use trogonai_proto::peers::v1alpha1 as proto;
mod support;
use support::*;

struct UnknownAuthorityDuringSeal {
    inner: DisposableContentFixture,
    store: StoreFixture,
    sender: trogon_peer::PeerId,
    injected: Arc<AtomicBool>,
}

impl ContentSeal for UnknownAuthorityDuringSeal {
    async fn seal(&self, scope: &PeerAccess, text: &MessageText) -> Result<ContentBinding, PeerPortError> {
        let binding = self.inner.seal(scope, text).await?;
        let snapshot = self
            .store
            .read_stream(ReadStreamRequest {
                stream_id: &self.sender,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|_| PeerPortError::Integrity)?;
        let mut unknown = snapshot.events.first().ok_or(PeerPortError::Integrity)?.event.clone();
        unknown.id = "00000000-0000-4000-8000-fffffffffff4"
            .parse()
            .map_err(|_| PeerPortError::Integrity)?;
        unknown.r#type = "trogonai.peers.future.PeerAuthorityTransferred".into();
        self.store
            .append_stream(AppendStreamRequest {
                stream_id: &self.sender,
                stream_write_precondition: snapshot.current_position.into(),
                events: vec![unknown],
            })
            .await
            .map_err(|_| PeerPortError::Integrity)?;
        self.injected.store(true, Ordering::SeqCst);
        Ok(binding)
    }
}

#[tokio::test]
async fn send_rejects_unknown_authority_committed_during_content_sealing() -> TestResult {
    let f = Fixture::new().await?;
    assert!(
        f.app()
            .send(&f.bob, f.send("wrong-owner", "reject before storage"))
            .await
            .is_err()
    );
    let sender = trogon_peer::PeerId::parse(f.a.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let injected = Arc::new(AtomicBool::new(false));
    let app = PeerApplication::new(
        f.store.clone(),
        f.policy.clone(),
        f.clock.clone(),
        UnknownAuthorityDuringSeal {
            inner: f.content.clone(),
            store: f.store.clone(),
            sender: sender.clone(),
            injected: injected.clone(),
        },
        f.cache.clone(),
        f.ids.clone(),
        f.catalog.clone(),
    );
    let result = app.send(&f.alice, f.send("unknown-seal", "fail closed")).await;
    assert!(
        injected.load(Ordering::SeqCst),
        "the public content seam must commit the unknown event"
    );
    assert!(
        matches!(result, Err(PeerApplicationError::History(HistoryError::UnknownEvent))),
        "unknown authority must prevent acceptance: {result:?}"
    );
    let history = f
        .store
        .read_stream(ReadStreamRequest {
            stream_id: &sender,
            from: ReadFrom::Beginning,
        })
        .await?;
    assert_eq!(
        history.events.len(),
        3,
        "no message may commit after the unknown authority event"
    );
    Ok(())
}

fn heartbeat_request(attachment: &proto::AttachmentRef) -> proto::HeartbeatRequest {
    proto::HeartbeatRequest {
        attachment_ref: attachment.clone().into(),
        availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        ..Default::default()
    }
}

async fn peer_event_count(store: &StoreFixture, peer: &PeerId) -> TestResult<usize> {
    Ok(store
        .read_stream(ReadStreamRequest {
            stream_id: peer,
            from: ReadFrom::Beginning,
        })
        .await?
        .events
        .len())
}

// Repeat the last valid heartbeat without re-reading thousands of prefixes.
async fn pad_after_heartbeat(store: &StoreFixture, peer: &PeerId, remaining: usize) -> TestResult {
    let before = store
        .read_stream(ReadStreamRequest {
            stream_id: peer,
            from: ReadFrom::Beginning,
        })
        .await?;
    let template = before.events.last().ok_or(PeerPortError::Integrity)?.event.clone();
    let target = usize::try_from(MAX_HISTORY_EVENTS)? - remaining;
    store
        .append_stream(AppendStreamRequest {
            stream_id: peer,
            stream_write_precondition: before.current_position.into(),
            events: vec![template; target - before.events.len()],
        })
        .await?;
    assert_eq!(peer_event_count(store, peer).await?, target);
    Ok(())
}

#[tokio::test]
async fn exhausted_peer_history_keeps_exact_receipt_retry_and_stays_readable() -> TestResult {
    let f = Fixture::new().await?;
    let peer = PeerId::parse(f.a.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let service = PeerService::new(f.store.clone(), f.policy.clone(), f.clock.clone());

    let accepted = f
        .app()
        .send(&f.alice, f.send("capacity-receipt", "retain exact receipt"))
        .await?;
    service.heartbeat(&f.alice, heartbeat_request(&f.a)).await?;
    pad_after_heartbeat(&f.store, &peer, 1).await?;

    f.store.lose_append_reply.store(true, Ordering::SeqCst);
    assert!(
        service.heartbeat(&f.alice, heartbeat_request(&f.a)).await.is_err(),
        "the capacity-filling heartbeat must commit before its reply is lost"
    );
    assert_eq!(peer_event_count(&f.store, &peer).await?, 4096);

    let appends = f.store.appends.load(Ordering::SeqCst);
    let receipt = f
        .app()
        .send(&f.alice, f.send("capacity-receipt", "retain exact receipt"))
        .await?;
    assert_eq!(receipt.message, accepted.message);
    assert_eq!(f.store.appends.load(Ordering::SeqCst), appends);
    assert_eq!(peer_event_count(&f.store, &peer).await?, 4096);

    *f.clock.time.lock().map_err(|_| PeerPortError::Unavailable)? += chrono::Duration::seconds(1);
    let refused = service.heartbeat(&f.alice, heartbeat_request(&f.a)).await;
    assert!(
        matches!(
            &refused,
            Err(PeerApplicationError::Heartbeat(
                trogon_decider_runtime::CommandError::ReplayLimitExceeded(_)
            ))
        ),
        "a new heartbeat past capacity must refuse without appending: {refused:?}"
    );
    assert_eq!(f.store.appends.load(Ordering::SeqCst), appends);
    assert_eq!(peer_event_count(&f.store, &peer).await?, 4096);

    let seals = f.content.calls.load(Ordering::SeqCst);
    assert!(matches!(
        f.app().send(&f.alice, f.send("fresh", "no room")).await,
        Err(PeerApplicationError::History(HistoryError::Limit))
    ));
    assert_eq!(f.content.calls.load(Ordering::SeqCst), seals);

    let resumed = service.enroll(&f.alice, Fixture::enrollment("alice")).await?;
    assert_eq!(resumed.peer_id.as_deref(), Some(peer.as_str()));
    assert_eq!(resumed.attachment.attachment_ref.as_option(), Some(&f.a));
    assert_eq!(peer_event_count(&f.store, &peer).await?, 4096);
    let readable = f.history(&peer).await?;
    assert_eq!(readable.enrollment.peer_id.as_deref(), Some(peer.as_str()));
    assert_eq!(readable.attachment.attachment_ref.as_option(), Some(&f.a));
    assert_eq!(readable.outbox.len(), 1);
    Ok(())
}

#[tokio::test]
async fn exhausted_recipient_refuses_fresh_send_before_seal_and_keeps_exact_retry() -> TestResult {
    let f = Fixture::new().await?;
    let peer = PeerId::parse(f.b.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let service = PeerService::new(f.store.clone(), f.policy.clone(), f.clock.clone());
    let accepted = f.intake("capacity-receipt", "retain exact receipt").await?;
    service.heartbeat(&f.bob, heartbeat_request(&f.b)).await?;
    pad_after_heartbeat(&f.store, &peer, 0).await?;

    let seals = f.content.calls.load(Ordering::SeqCst);
    let appends = f.store.appends.load(Ordering::SeqCst);
    assert!(matches!(
        f.app().send(&f.alice, f.send("fresh", "no room")).await,
        Err(PeerApplicationError::History(HistoryError::Limit))
    ));
    assert_eq!(f.content.calls.load(Ordering::SeqCst), seals);
    assert!(matches!(
        f.app().prepare_batch(&f.bob, f.prepare()).await,
        Err(PeerApplicationError::History(HistoryError::Limit))
    ));
    assert_eq!(f.cache.calls.load(Ordering::SeqCst), 0);

    let receipt = f
        .app()
        .send(&f.alice, f.send("capacity-receipt", "retain exact receipt"))
        .await?;
    assert_eq!(receipt.message, accepted.message);
    assert_eq!(f.store.appends.load(Ordering::SeqCst), appends);
    Ok(())
}

struct HeartbeatDuringOpen<'a>(&'a Fixture);

impl trogon_peer_service::ContentOpen for HeartbeatDuringOpen<'_> {
    async fn open(&self, scope: &PeerAccess, binding: &ContentBinding) -> Result<Option<MessageText>, PeerPortError> {
        let f = self.0;
        PeerService::new(f.store.clone(), f.policy.clone(), f.clock.clone())
            .heartbeat(&f.bob, heartbeat_request(&f.b))
            .await
            .map_err(|error| PeerPortError::Backend(Box::new(error)))?;
        trogon_peer_service::ContentOpen::open(&f.content, scope, binding).await
    }
}

#[tokio::test]
async fn exhausted_history_during_open_orphans_only_the_rejected_presentation() -> TestResult {
    let f = Fixture::new().await?;
    f.intake("race", "pending context").await?;
    let peer = PeerId::parse(f.b.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    PeerService::new(f.store.clone(), f.policy.clone(), f.clock.clone())
        .heartbeat(&f.bob, heartbeat_request(&f.b))
        .await?;
    pad_after_heartbeat(&f.store, &peer, 1).await?;
    let app = PeerApplication::new(
        f.store.clone(),
        f.policy.clone(),
        f.clock.clone(),
        HeartbeatDuringOpen(&f),
        f.cache.clone(),
        f.ids.clone(),
        f.catalog.clone(),
    );
    assert!(matches!(
        app.prepare_batch(&f.bob, f.prepare()).await,
        Err(PeerApplicationError::Message(
            trogon_decider_runtime::CommandError::ReplayLimitExceeded(_)
        ))
    ));
    assert_eq!(peer_event_count(&f.store, &peer).await?, 4096);
    assert!(f.history(&peer).await?.batches.is_empty());
    let orphans = f.cache.orphans.lock().map_err(|_| PeerPortError::Unavailable)?;
    let records = f.cache.records.lock().map_err(|_| PeerPortError::Unavailable)?;
    assert_eq!(orphans.len(), 1);
    assert_eq!(records.len(), 1);
    assert!(records.contains_key(&orphans[0]));
    Ok(())
}

enum BlockedWrite {
    Intake,
    Disposition,
    Settlement,
}

#[tokio::test]
async fn independent_delivery_after_blocked_intake() -> TestResult {
    check_independent_delivery(BlockedWrite::Intake).await
}

#[tokio::test]
async fn independent_delivery_after_blocked_disposition() -> TestResult {
    check_independent_delivery(BlockedWrite::Disposition).await
}

#[tokio::test]
async fn independent_delivery_after_blocked_settlement() -> TestResult {
    check_independent_delivery(BlockedWrite::Settlement).await
}

async fn check_independent_delivery(write: BlockedWrite) -> TestResult {
    let f = Fixture::new().await?;
    let (_, available_ref) = f.add_peer("available").await?;
    let blocked = PeerId::parse(f.b.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let available = PeerId::parse(available_ref.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let sender = PeerId::parse(f.a.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let service = PeerService::new(f.store.clone(), f.policy.clone(), f.clock.clone());

    let first = f.app().send(&f.alice, f.send("blocked", "capacity first")).await?;
    if !matches!(write, BlockedWrite::Intake) {
        // Make only the first body unavailable so it needs a terminal disposition.
        f.content.bodies.lock().map_err(|_| PeerPortError::Unavailable)?.clear();
    }
    let mut next_request = f.send("independent", "still deliver");
    next_request.recipient_peer_id = available_ref.peer_id.clone();
    let second = f.app().send(&f.alice, next_request).await?;
    let first_id = MessageId::new(first.message.message_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let second_id = MessageId::new(second.message.message_id.clone().ok_or(PeerPortError::Integrity)?)?;

    let (full, dispositions) = match write {
        BlockedWrite::Intake | BlockedWrite::Disposition => {
            service.heartbeat(&f.bob, heartbeat_request(&f.b)).await?;
            (&blocked, 0)
        }
        BlockedWrite::Settlement => {
            service.heartbeat(&f.alice, heartbeat_request(&f.a)).await?;
            (&sender, 1)
        }
    };
    pad_after_heartbeat(&f.store, full, 0).await?;
    assert!(f.history(&blocked).await?.inbox.is_empty());
    assert!(f.history(&available).await?.inbox.is_empty());

    let appends = f.store.appends.load(Ordering::SeqCst);
    let ids = [first_id, second_id];
    for _ in 0..2 {
        let result = f.app().reconcile(&f.alice, &sender, &ids, WorkLimit::new(2)?).await;
        assert!(matches!(
            result,
            Err(PeerApplicationError::Message(
                trogon_decider_runtime::CommandError::ReplayLimitExceeded(_)
            ))
        ));
        assert_eq!(
            peer_event_count(&f.store, full).await?,
            usize::try_from(MAX_HISTORY_EVENTS)?
        );
        let first_recipient = f.history(&blocked).await?;
        assert!(first_recipient.inbox.is_empty());
        assert_eq!(first_recipient.dispositions.len(), dispositions);
        assert!(!f.history(&sender).await?.outbox[0].settlement.is_set());
        let delivered = f.history(&available).await?;
        assert_eq!(delivered.inbox.len(), 1);
        assert_eq!(delivered.inbox[0].message, second.message);
        assert_eq!(f.store.appends.load(Ordering::SeqCst), appends + 1 + dispositions);
    }
    Ok(())
}
