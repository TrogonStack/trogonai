use std::time::Duration;

use super::*;
use async_nats::header::NATS_MESSAGE_ID;
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_nats::NatsToken;
use trogon_session_store::{SessionError, SessionKey};

fn config(tenant: &TenantAccount) -> Config {
    Config {
        name: SENDER_RECOVERY_STREAM.into(),
        subjects: vec![sender_recovery_subjects(tenant)],
        deny_purge: true,
        deny_delete: true,
        allow_atomic_publish: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn journal_keeps_one_sealed_value_across_conflicts_retries_and_reopen() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let authority = Arc::new(history::sealing_authority(&tenant, SENDER_RECOVERY_STREAM));
    let stream = js.create_stream(config(&tenant)).await.unwrap();
    let key = session_key();
    let attempt = "attempt";
    let first = SenderRecoveryJournal::open(&js, tenant.clone(), authority.clone())
        .await
        .unwrap();
    let second = SenderRecoveryJournal::open(&server.jetstream().await, tenant.clone(), authority.clone())
        .await
        .unwrap();
    assert!(first.read(&key, attempt).await.unwrap().is_none());

    let left = b"original sender recovery coordinates";
    let right = b"conflicting sender recovery coordinates";
    let raced = tokio::join!(first.stage(&key, attempt, left), second.stage(&key, attempt, right));
    assert!(matches!(
        raced,
        (Ok(()), Err(SessionError::AssistantMessageConflict)) | (Err(SessionError::AssistantMessageConflict), Ok(()))
    ));
    assert_eq!(stream.get_info().await.unwrap().state.messages, 1);
    let stored = first.read(&key, attempt).await.unwrap().unwrap();
    assert!(stored.as_slice() == left || stored.as_slice() == right);
    first.stage(&key, attempt, stored.as_slice()).await.unwrap();
    assert!(matches!(
        first.stage(&key, attempt, b"different").await,
        Err(SessionError::AssistantMessageConflict)
    ));

    let record = stream.get_raw_message(1).await.unwrap();
    assert!(
        !record
            .payload
            .windows(stored.len())
            .any(|part| part == stored.as_slice())
    );
    assert!(!record.payload.windows(left.len()).any(|part| part == left));
    assert!(!record.payload.windows(right.len()).any(|part| part == right));
    drop(first);
    drop(second);

    let reopened = SenderRecoveryJournal::open(&server.jetstream().await, tenant.clone(), authority.clone())
        .await
        .unwrap();
    reopened.stage(&key, attempt, stored.as_slice()).await.unwrap();
    assert!(
        reopened
            .read(&key, attempt)
            .await
            .unwrap()
            .is_some_and(|bytes| bytes.as_slice() == stored.as_slice())
    );

    let other_key = SessionKey::new(key.namespace().clone(), "another-session").unwrap();
    assert!(reopened.read(&other_key, attempt).await.unwrap().is_none());
    reopened.stage(&other_key, attempt, b"other session").await.unwrap();
    assert!(reopened.read(&key, "replacement").await.unwrap().is_none());
    reopened.stage(&key, "replacement", b"other attempt").await.unwrap();
    assert_eq!(
        reopened.read(&key, attempt).await.unwrap().unwrap().as_slice(),
        stored.as_slice()
    );
    assert_eq!(stream.get_info().await.unwrap().state.messages, 3);

    let other = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    assert!(!reopened.belongs_to(&other));
    authority
        .kms()
        .set_admission(trogon_key_management::test_support::TestAdmission::Paused)
        .unwrap();
    assert!(matches!(
        reopened.read(&key, attempt).await,
        Err(SessionError::Authentication(_))
    ));
    assert!(
        reopened
            .stage(
                &SessionKey::new(NatsToken::new("workspace").unwrap(), "paused").unwrap(),
                attempt,
                stored.as_slice(),
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn journal_refuses_missing_weakened_and_replaced_streams() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let authority = Arc::new(history::sealing_authority(&tenant, SENDER_RECOVERY_STREAM));
    let open = || SenderRecoveryJournal::open(&js, tenant.clone(), authority.clone());
    assert!(open().await.is_err());
    js.create_stream(config(&tenant)).await.unwrap();
    let original = open().await.unwrap();
    let other = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    assert!(
        SenderRecoveryJournal::open(&js, other, authority.clone())
            .await
            .is_err()
    );
    js.update_stream(Config {
        max_age: Duration::from_secs(15),
        ..config(&tenant)
    })
    .await
    .unwrap();
    assert!(open().await.is_err());
    assert!(matches!(
        original.read(&session_key(), "attempt").await,
        Err(SessionError::UnsupportedHistory)
    ));
    js.delete_stream(SENDER_RECOVERY_STREAM).await.unwrap();
    let replacement = js.create_stream(config(&tenant)).await.unwrap();
    assert!(matches!(
        original.stage(&session_key(), "attempt", b"recovery").await,
        Err(SessionError::SourceChanged)
    ));
    assert_eq!(replacement.get_info().await.unwrap().state.messages, 0);
}

#[tokio::test]
async fn journal_isolates_identical_requests_between_tenants_and_refuses_copied_envelopes() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let other = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let mut profile = config(&tenant);
    profile.subjects.push(sender_recovery_subjects(&other));
    let stream = js.create_stream(profile).await.unwrap();
    let key = session_key();
    let authority = Arc::new(history::sealing_authority(&tenant, SENDER_RECOVERY_STREAM));
    let other_keys = Arc::new(history::sealing_authority(&other, SENDER_RECOVERY_STREAM));
    for (owner, payload, keys) in [(&tenant, b"one", authority.clone()), (&other, b"two", other_keys)] {
        let journal = SenderRecoveryJournal::open(&js, owner.clone(), keys).await.unwrap();
        journal.stage(&key, "attempt", payload).await.unwrap();
        assert_eq!(
            journal.read(&key, "attempt").await.unwrap().unwrap().as_slice(),
            payload
        );
    }
    let first = stream.get_raw_message(1).await.unwrap();
    let second = stream.get_raw_message(2).await.unwrap();
    assert_ne!(first.headers.get(NATS_MESSAGE_ID), second.headers.get(NATS_MESSAGE_ID));
    let journal = SenderRecoveryJournal::open(&js, tenant.clone(), authority)
        .await
        .unwrap();
    let location = |attempt: &str| {
        format!(
            "{tenant}.model_access.v1.sender_recovery.{}.{}",
            hex::encode(Sha256::digest(key.subject().as_bytes())),
            hex::encode(Sha256::digest(attempt.as_bytes()))
        )
    };
    let target = location("copied");
    let domain = Uuid::new_v5(&Uuid::NAMESPACE_URL, b"trogonai.model_access.v1.sender_recovery");
    let event = CommandId::derive(&domain, target.as_bytes()).event_id(0);
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(NATS_MESSAGE_ID, event.to_string());
    headers.insert(TROGON_EVENT_TYPE, "trogonai.model_access.v1.SenderRecoveryRecord");
    js.publish_with_headers(target, headers, first.payload.clone())
        .await
        .unwrap()
        .await
        .unwrap();
    assert!(matches!(
        journal.read(&key, "copied").await,
        Err(SessionError::Authentication(_))
    ));
    js.publish(location("missing"), first.payload)
        .await
        .unwrap()
        .await
        .unwrap();
    assert!(matches!(
        journal.read(&key, "missing").await,
        Err(SessionError::SourceChanged)
    ));
}
