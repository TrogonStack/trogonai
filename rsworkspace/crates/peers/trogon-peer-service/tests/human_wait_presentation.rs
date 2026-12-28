use std::sync::atomic::Ordering;
use trogon_peer_service::{
    ContentBinding, ContentOpen, MessageText, PeerAccess, PeerApplication, PeerPortError, PeerService,
};
use trogonai_proto::peers::v1alpha1 as proto;

mod support;
use support::*;

fn assert_retry_unavailable(response: &proto::PrepareBatchResponse) {
    assert!(!response.batch.is_set());
    assert!(response.messages.is_empty());
    assert_eq!(
        response.content_availability.and_then(|value| value.as_known()),
        Some(proto::ContentAvailability::CONTENT_AVAILABILITY_RETRY_UNAVAILABLE)
    );
}

async fn report_condition(
    f: &Fixture,
    availability: proto::PeerAvailability,
    condition: Option<proto::PeerCondition>,
) -> TestResult<()> {
    *f.clock
        .time
        .lock()
        .map_err(|_| trogon_peer_service::PeerPortError::Unavailable)? += chrono::Duration::seconds(1);
    PeerService::new(f.store.clone(), f.policy.clone(), f.clock.clone())
        .heartbeat(
            &f.bob,
            proto::HeartbeatRequest {
                attachment_ref: f.b.clone().into(),
                availability: Some(availability.into()),
                condition: condition.map(Into::into),
                ..Default::default()
            },
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn approval_and_input_defer_fresh_prepare_while_busy_without_condition_still_prepares() -> TestResult {
    let f = Fixture::new().await?;
    f.intake("key", "payload").await?;
    for condition in [
        proto::PeerCondition::PEER_CONDITION_APPROVAL,
        proto::PeerCondition::PEER_CONDITION_INPUT,
    ] {
        report_condition(&f, proto::PeerAvailability::PEER_AVAILABILITY_BLOCKED, Some(condition)).await?;
        let before = f.store.appends.load(Ordering::SeqCst);
        assert_retry_unavailable(&f.app().prepare_batch(&f.bob, f.prepare()).await?);
        assert_eq!(f.store.appends.load(Ordering::SeqCst), before);
    }
    report_condition(&f, proto::PeerAvailability::PEER_AVAILABILITY_BUSY, None).await?;
    let busy = f.app().prepare_batch(&f.bob, f.prepare()).await?;
    assert!(busy.batch.is_set());
    assert_eq!(busy.messages.len(), 1);
    assert_eq!(
        busy.content_availability.and_then(|value| value.as_known()),
        Some(proto::ContentAvailability::CONTENT_AVAILABILITY_AVAILABLE)
    );
    Ok(())
}

#[tokio::test]
async fn ready_clears_human_wait_and_allows_fresh_preparation() -> TestResult {
    let f = Fixture::new().await?;
    f.intake("key", "payload").await?;
    report_condition(
        &f,
        proto::PeerAvailability::PEER_AVAILABILITY_BLOCKED,
        Some(proto::PeerCondition::PEER_CONDITION_APPROVAL),
    )
    .await?;
    assert_retry_unavailable(&f.app().prepare_batch(&f.bob, f.prepare()).await?);
    report_condition(&f, proto::PeerAvailability::PEER_AVAILABILITY_READY, None).await?;
    let prepared = f.app().prepare_batch(&f.bob, f.prepare()).await?;
    assert!(prepared.batch.is_set());
    assert_eq!(prepared.messages.len(), 1);
    Ok(())
}

#[tokio::test]
async fn human_wait_blocks_cached_batch_replay_without_returning_content() -> TestResult {
    let f = Fixture::new().await?;
    f.intake("key", "payload").await?;
    let prepared = f.app().prepare_batch(&f.bob, f.prepare()).await?;
    assert!(prepared.batch.is_set());
    assert_eq!(prepared.messages.len(), 1);
    report_condition(
        &f,
        proto::PeerAvailability::PEER_AVAILABILITY_BLOCKED,
        Some(proto::PeerCondition::PEER_CONDITION_INPUT),
    )
    .await?;
    let before = f.store.appends.load(Ordering::SeqCst);
    assert_retry_unavailable(&f.app().prepare_batch(&f.bob, f.prepare()).await?);
    assert_eq!(f.store.appends.load(Ordering::SeqCst), before);
    report_condition(&f, proto::PeerAvailability::PEER_AVAILABILITY_READY, None).await?;
    assert_eq!(f.app().prepare_batch(&f.bob, f.prepare()).await?, prepared);
    Ok(())
}

#[tokio::test]
async fn stale_attachment_fails_live_lease_before_human_wait_deferral() -> TestResult {
    let mut f = Fixture::new().await?;
    f.intake("key", "payload").await?;
    report_condition(
        &f,
        proto::PeerAvailability::PEER_AVAILABILITY_BLOCKED,
        Some(proto::PeerCondition::PEER_CONDITION_APPROVAL),
    )
    .await?;
    let stale = f.prepare();
    f.advance_and_resume(chrono::Duration::seconds(10)).await?;
    assert!(matches!(
        f.app().prepare_batch(&f.bob, stale).await,
        Err(trogon_peer_service::PeerApplicationError::Evidence(
            trogon_peer::MessageError::Guard(trogon_peer::HeartbeatError::Fenced)
        ))
    ));
    Ok(())
}

struct HumanWaitAfterContentOpen<'a> {
    fixture: &'a Fixture,
    condition: proto::PeerCondition,
}

impl ContentOpen for HumanWaitAfterContentOpen<'_> {
    async fn open(&self, scope: &PeerAccess, binding: &ContentBinding) -> Result<Option<MessageText>, PeerPortError> {
        let text = ContentOpen::open(&self.fixture.content, scope, binding).await?;
        report_condition(
            self.fixture,
            proto::PeerAvailability::PEER_AVAILABILITY_BLOCKED,
            Some(self.condition),
        )
        .await
        .map_err(|_| PeerPortError::Unavailable)?;
        Ok(text)
    }
}

#[tokio::test]
async fn heartbeat_after_content_open_defers_preparation_and_orphans_only_the_loser() -> TestResult {
    for condition in [
        proto::PeerCondition::PEER_CONDITION_APPROVAL,
        proto::PeerCondition::PEER_CONDITION_INPUT,
    ] {
        let f = Fixture::new().await?;
        f.intake("human-wait-race", "defer until ready").await?;
        let racing = PeerApplication::new(
            f.store.clone(),
            f.policy.clone(),
            f.clock.clone(),
            HumanWaitAfterContentOpen { fixture: &f, condition },
            f.cache.clone(),
            f.ids.clone(),
            f.catalog.clone(),
        );
        let before = f.store.appends.load(Ordering::SeqCst);
        assert_retry_unavailable(&racing.prepare_batch(&f.bob, f.prepare()).await?);
        assert_eq!(
            f.store.appends.load(Ordering::SeqCst),
            before + 1,
            "only the heartbeat may append"
        );
        let recipient = trogon_peer::PeerId::parse(f.b.peer_id.as_deref().ok_or(PeerPortError::Integrity)?)?;
        let state = f.history(&recipient).await?;
        assert!(state.awaiting_human());
        assert!(state.batches.is_empty());
        {
            let records = f.cache.records.lock().map_err(|_| PeerPortError::Integrity)?;
            let orphans = f.cache.orphans.lock().map_err(|_| PeerPortError::Integrity)?;
            assert_eq!(records.len(), 1);
            assert_eq!(orphans.len(), 1);
            assert!(records.keys().all(|key| orphans.contains(key)));
        }
        report_condition(&f, proto::PeerAvailability::PEER_AVAILABILITY_READY, None).await?;
        let prepared = f.app().prepare_batch(&f.bob, f.prepare()).await?;
        assert!(prepared.batch.is_set());
        assert_eq!(prepared.messages.len(), 1);
        assert_eq!(prepared.messages[0].text.as_deref(), Some("defer until ready"));
        assert_eq!(f.app().prepare_batch(&f.bob, f.prepare()).await?, prepared);
        assert_eq!(f.cache.records.lock().map_err(|_| PeerPortError::Integrity)?.len(), 2);
        assert_eq!(f.cache.orphans.lock().map_err(|_| PeerPortError::Integrity)?.len(), 1);
    }
    Ok(())
}
