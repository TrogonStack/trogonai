use std::sync::atomic::Ordering;
use trogon_peer::{MessageId, PeerId, TrustedPeerOwner};
use trogon_peer_service::PeerApplicationError;
use trogonai_proto::peers::v1alpha1 as proto;
mod support;
use support::*;

fn sender_and_id(f: &Fixture, sent: &proto::SendResponse) -> TestResult<(PeerId, MessageId)> {
    Ok((
        PeerId::parse(f.a.peer_id.clone().ok_or(PeerPortError::Integrity)?)?,
        MessageId::new(sent.message.message_id.clone().ok_or(PeerPortError::Integrity)?)?,
    ))
}

#[tokio::test]
async fn cancel_pending_settles_intaken_offline_recipient_without_opening_body() -> TestResult {
    let f = Fixture::new().await?;
    let sent = f.intake("cancel-intake", "secret body").await?;
    let (sender, id) = sender_and_id(&f, &sent)?;
    let recipient = PeerId::parse(f.b.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let content_calls = f.content.calls.load(Ordering::SeqCst);
    f.app().cancel_pending(&f.alice, &sender, &id).await?;
    assert_eq!(f.content.calls.load(Ordering::SeqCst), content_calls);
    assert_eq!(
        f.history(&sender).await?.outbox[0]
            .settlement
            .outcome
            .and_then(|v| v.as_known()),
        Some(proto::PreparationOutcome::PREPARATION_OUTCOME_CANCELLED)
    );
    assert_eq!(
        f.history(&recipient).await?.dispositions[0]
            .outcome
            .and_then(|v| v.as_known()),
        Some(proto::PreparationOutcome::PREPARATION_OUTCOME_CANCELLED)
    );
    let status = f
        .app()
        .status(
            &f.alice,
            proto::StatusRequest {
                attachment_ref: f.a.clone().into(),
                idempotency_key: Some("cancel-intake".into()),
            },
        )
        .await?;
    assert_eq!(
        status.status.and_then(|v| v.as_known()),
        Some(proto::MessageStatus::MESSAGE_STATUS_CANCELLED)
    );
    Ok(())
}

#[tokio::test]
async fn cancel_pending_is_idempotent_and_leaves_later_messages_preparable() -> TestResult {
    let f = Fixture::new().await?;
    let cancelled = f.intake("cancel-first", "drop me").await?;
    let kept = f.intake("keep-second", "deliver me").await?;
    let (sender, cancelled_id) = sender_and_id(&f, &cancelled)?;
    f.app().cancel_pending(&f.alice, &sender, &cancelled_id).await?;
    f.app().cancel_pending(&f.alice, &sender, &cancelled_id).await?;
    let prepared = f.app().prepare_batch(&f.bob, f.prepare()).await?;
    assert_eq!(prepared.messages.len(), 1);
    assert_eq!(prepared.messages[0].metadata.message_id, kept.message.message_id);
    assert_eq!(
        prepared.messages[0].text.as_deref(),
        Some("deliver me")
    );
    Ok(())
}

#[tokio::test]
async fn cancel_pending_rejects_prepared_or_settled_success_and_crossed_scope() -> TestResult {
    let f = Fixture::new().await?;
    let sent = f.intake("prepared", "already assigned").await?;
    let (sender, id) = sender_and_id(&f, &sent)?;
    f.app().prepare_batch(&f.bob, f.prepare()).await?;
    assert!(matches!(
        f.app().cancel_pending(&f.alice, &sender, &id).await,
        Err(PeerApplicationError::Scope)
    ));

    let foreign = TrustedPeerOwner::new(f.alice.tenant().clone(), trogon_peer::CallerId::new("intruder")?);
    let before = f.store.reads.load(Ordering::SeqCst);
    assert!(matches!(
        f.app().cancel_pending(&foreign, &sender, &id).await,
        Err(PeerApplicationError::Denied(_) | PeerApplicationError::Scope)
    ));
    assert_eq!(f.store.reads.load(Ordering::SeqCst), before);

    let settled = Fixture::new().await?;
    let sent = settled.intake("success", "ack me").await?;
    let (sender, id) = sender_and_id(&settled, &sent)?;
    settled.app().prepare_batch(&settled.bob, settled.prepare()).await?;
    settled
        .app()
        .reconcile(
            &settled.alice,
            &sender,
            std::slice::from_ref(&id),
            WorkLimit::new(1)?,
        )
        .await?;
    assert_eq!(
        settled.history(&sender).await?.outbox[0]
            .settlement
            .outcome
            .and_then(|v| v.as_known()),
        Some(proto::PreparationOutcome::PREPARATION_OUTCOME_BATCH_PREPARED)
    );
    assert!(matches!(
        settled.app().cancel_pending(&settled.alice, &sender, &id).await,
        Err(PeerApplicationError::Scope)
    ));
    Ok(())
}

#[tokio::test]
async fn cancel_pending_settles_before_intake_without_content_open() -> TestResult {
    let f = Fixture::new().await?;
    let sent = f.app().send(&f.alice, f.send("pre-intake", "never shown")).await?;
    let (sender, id) = sender_and_id(&f, &sent)?;
    let content_calls = f.content.calls.load(Ordering::SeqCst);
    f.app().cancel_pending(&f.alice, &sender, &id).await?;
    assert_eq!(f.content.calls.load(Ordering::SeqCst), content_calls);
    assert_eq!(
        f.history(&sender).await?.outbox[0]
            .settlement
            .outcome
            .and_then(|v| v.as_known()),
        Some(proto::PreparationOutcome::PREPARATION_OUTCOME_CANCELLED)
    );
    let recipient = PeerId::parse(f.b.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    assert!(f.history(&recipient).await?.inbox.is_empty());
    assert_eq!(f.history(&recipient).await?.dispositions.len(), 1);
    Ok(())
}
