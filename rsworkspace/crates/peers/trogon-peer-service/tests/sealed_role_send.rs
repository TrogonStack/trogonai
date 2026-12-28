use std::sync::atomic::Ordering;
use trogon_peer::{MessageId, PeerId, SealedContentRef, TenantId};
use trogon_peer_service::{ContentBinding, PeerApplicationError, PeerClock, PeerPortError};
use trogonai_proto::peers::v1alpha1 as proto;

mod support;
use support::*;

fn role_target() -> proto::PrivateRoleTarget {
    proto::PrivateRoleTarget {
        role_id: Some("reviewer".into()),
        budget: Some(3),
        required_capabilities: vec![],
    }
}

fn role_send(f: &Fixture, key: &str, text: Option<&str>) -> proto::SendRequest {
    proto::SendRequest {
        attachment_ref: f.a.clone().into(),
        recipient_peer_id: None,
        idempotency_key: Some(key.into()),
        text: text.map(str::to_owned),
        private_role: role_target().into(),
        ..Default::default()
    }
}

fn recipient(f: &Fixture) -> TestResult<PeerId> {
    Ok(PeerId::parse(f.b.peer_id.clone().ok_or(PeerPortError::Integrity)?)?)
}

#[tokio::test]
async fn seal_pending_role_then_send_sealed_reuses_binding_without_resealing() -> TestResult {
    let f = Fixture::new().await?;
    let seals_before = f.content.calls.load(Ordering::SeqCst);
    let binding = f
        .app()
        .seal_pending_role(&f.alice, &role_send(&f, "sealed-role", Some("hello")))
        .await?;
    assert_eq!(f.content.calls.load(Ordering::SeqCst), seals_before + 1);
    assert_eq!(binding.tenant(), f.alice.tenant());
    assert_eq!(binding.content().size(), 5);

    let deferred = role_send(&f, "sealed-role", None);
    let accepted = f
        .app()
        .send_sealed_to_role(&f.alice, deferred.clone(), recipient(&f)?, binding.clone(), u64::MAX)
        .await?;
    assert_eq!(f.content.calls.load(Ordering::SeqCst), seals_before + 2);
    assert_eq!(accepted.message.content_size_bytes, Some(5));
    assert_eq!(accepted.message.recipient_peer_id.as_deref(), f.b.peer_id.as_deref());

    let retry = f
        .app()
        .send_sealed_to_role(&f.alice, deferred, recipient(&f)?, binding, u64::MAX)
        .await?;
    assert_eq!(retry.message.message_id, accepted.message.message_id);
    assert_eq!(f.content.calls.load(Ordering::SeqCst), seals_before + 3);

    let id = MessageId::new(accepted.message.message_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let sender = PeerId::parse(f.a.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    f.app()
        .reconcile(&f.alice, &sender, &[id], trogon_peer_service::WorkLimit::new(1)?)
        .await?;
    let bob = f.history(&recipient(&f)?).await?;
    assert!(
        bob.inbox
            .iter()
            .any(|entry| entry.message.message_id == accepted.message.message_id)
    );
    Ok(())
}

#[tokio::test]
async fn send_to_role_still_seals_plaintext_requests() -> TestResult {
    let f = Fixture::new().await?;
    let seals_before = f.content.calls.load(Ordering::SeqCst);
    let accepted = f
        .app()
        .send_to_role(&f.alice, role_send(&f, "live-role", Some("body")), recipient(&f)?)
        .await?;
    assert_eq!(f.content.calls.load(Ordering::SeqCst), seals_before + 1);
    assert_eq!(accepted.message.content_size_bytes, Some(4));
    Ok(())
}

#[tokio::test]
async fn seal_pending_role_rejects_invalid_role_send_shape() -> TestResult {
    let f = Fixture::new().await?;
    let mut with_recipient = role_send(&f, "bad-recipient", Some("hello"));
    with_recipient.recipient_peer_id = f.b.peer_id.clone();
    assert!(matches!(
        f.app().seal_pending_role(&f.alice, &with_recipient).await,
        Err(PeerApplicationError::Input)
    ));

    let mut with_reply = role_send(&f, "bad-reply", Some("hello"));
    with_reply.reply_to_message_id = Some("m1".into());
    assert!(matches!(
        f.app().seal_pending_role(&f.alice, &with_reply).await,
        Err(PeerApplicationError::Input | PeerApplicationError::Value(_))
    ));

    let mut missing_role = role_send(&f, "missing-role", Some("hello"));
    missing_role.private_role = Default::default();
    assert!(matches!(
        f.app().seal_pending_role(&f.alice, &missing_role).await,
        Err(PeerApplicationError::Input)
    ));

    assert!(matches!(
        f.app()
            .seal_pending_role(&f.alice, &role_send(&f, "missing-text", None))
            .await,
        Err(PeerApplicationError::Input)
    ));
    Ok(())
}

#[tokio::test]
async fn send_sealed_to_role_rejects_plaintext_and_foreign_bindings() -> TestResult {
    let f = Fixture::new().await?;
    let binding = f
        .app()
        .seal_pending_role(&f.alice, &role_send(&f, "keep", Some("hello")))
        .await?;

    assert!(matches!(
        f.app()
            .send_sealed_to_role(
                &f.alice,
                role_send(&f, "keep", Some("hello")),
                recipient(&f)?,
                binding.clone(),
                u64::MAX
            )
            .await,
        Err(PeerApplicationError::Input)
    ));

    let foreign = ContentBinding::from_content(TenantId::new("foreign")?, binding.content().clone());
    let deferred = role_send(&f, "keep", None);
    assert!(matches!(
        f.app()
            .send_sealed_to_role(&f.alice, deferred.clone(), recipient(&f)?, foreign, u64::MAX)
            .await,
        Err(PeerApplicationError::Scope | PeerApplicationError::Port(_))
    ));

    let wrong_size = ContentBinding::from_port(
        f.alice.tenant().clone(),
        SealedContentRef::new(proto::ClaimCheck {
            storage_ref: proto::StorageLocator {
                value: Some(binding.content().reference().as_str().into()),
            }
            .into(),
            digest: proto::Digest {
                algorithm: Some("sha256".into()),
                value: Some(binding.content().reference().integrity_digest().to_vec()),
            }
            .into(),
        })?,
        4,
        binding.content().semantic_fingerprint().to_vec(),
    )?;
    assert!(matches!(
        f.app()
            .send_sealed_to_role(&f.alice, deferred, recipient(&f)?, wrong_size, u64::MAX)
            .await,
        Err(PeerApplicationError::Scope | PeerApplicationError::Port(_))
    ));
    Ok(())
}

#[tokio::test]
async fn seal_pending_role_requires_the_same_live_attachment_after_seal() -> TestResult {
    let f = Fixture::new().await?;
    let seal = advancing_seal::AdvancingSeal {
        fixture: &f,
        elapsed: chrono::Duration::seconds(10),
        heartbeat: None,
    };
    let app = trogon_peer_service::PeerApplication::new(
        f.store.clone(),
        f.policy.clone(),
        f.clock.clone(),
        seal,
        f.cache.clone(),
        f.ids.clone(),
        f.catalog.clone(),
    );
    let seals_before = f.content.calls.load(Ordering::SeqCst);
    assert!(matches!(
        app.seal_pending_role(&f.alice, &role_send(&f, "expired", Some("hello")))
            .await,
        Err(PeerApplicationError::Evidence(trogon_peer::MessageError::Guard(
            trogon_peer::HeartbeatError::Expired
        )))
    ));
    assert_eq!(f.content.calls.load(Ordering::SeqCst), seals_before + 1);
    Ok(())
}

#[tokio::test]
async fn deferred_send_at_deadline_never_enters_the_outbox() -> TestResult {
    let f = Fixture::new().await?;
    let binding = f
        .app()
        .seal_pending_role(&f.alice, &role_send(&f, "deadline", Some("hello")))
        .await?;
    let deadline = u64::try_from(f.clock.now().timestamp_millis())?;
    let result = f
        .app()
        .send_sealed_to_role(
            &f.alice,
            role_send(&f, "deadline", None),
            recipient(&f)?,
            binding,
            deadline,
        )
        .await;
    assert!(matches!(result, Err(PeerApplicationError::Scope)));
    let sender = PeerId::parse(f.a.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    assert!(f.history(&sender).await?.outbox.is_empty());
    Ok(())
}
