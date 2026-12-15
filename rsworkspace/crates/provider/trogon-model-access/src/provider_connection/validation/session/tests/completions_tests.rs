use super::super::journal::Scope;
use super::*;
use sha2::Digest as _;
use trogon_session_store::SessionError;

fn config(tenant: &TenantAccount) -> Config {
    Config {
        name: PRIMARY_COMPLETIONS_STREAM.into(),
        subjects: vec![primary_completion_subjects(tenant)],
        deny_purge: true,
        deny_delete: true,
        allow_atomic_publish: true,
        ..Default::default()
    }
}

fn scope() -> Scope {
    let invocation = Uuid::new_v4();
    Scope {
        invocation,
        key: session_key(),
        event: CommandId::derive(&invocation, b"fixture").event_id(0),
    }
}

#[tokio::test]
async fn journal_reopens_only_the_original_sealed_command() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let authority = Arc::new(history::sealing_authority(&tenant, PRIMARY_COMPLETIONS_STREAM));
    let stream = js.create_stream(config(&tenant)).await.unwrap();
    let journal = PrimaryCompletionJournal::open(&js, tenant.clone(), authority.clone())
        .await
        .unwrap();
    let target = scope();
    let command = b"original completion for the recorded generation";
    assert!(journal.read(&target).await.unwrap().is_none());
    journal.stage(&target, command).await.unwrap();
    drop(journal);

    let session = hex::encode(sha2::Sha256::digest(target.key.subject().as_bytes()));
    let subject = format!(
        "{tenant}.model_access.v1.primary_completion.{session}.{}",
        target.invocation
    );
    trogon_nats::validate_published_subject(&subject).unwrap();
    trogon_nats::validate_subject_pattern("*.model_access.v1.primary_completion.*.*").unwrap();
    let record = stream.get_last_raw_message_by_subject(&subject).await.unwrap();
    assert!(!record.payload.windows(command.len()).any(|part| part == command));

    let reopened = PrimaryCompletionJournal::open(&server.jetstream().await, tenant.clone(), authority.clone())
        .await
        .unwrap();
    reopened.stage(&target, command).await.unwrap();
    assert!(matches!(
        reopened.stage(&target, b"different").await,
        Err(SessionError::AssistantMessageConflict)
    ));
    assert_eq!(stream.get_info().await.unwrap().state.messages, 1);
    assert!(
        reopened
            .read(&target)
            .await
            .unwrap()
            .is_some_and(|bytes| bytes.as_slice() == command)
    );
    let other = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    assert!(!reopened.belongs_to(&other));
    let changed = Scope {
        key: SessionKey::new(target.key.namespace().clone(), "another-session").unwrap(),
        ..target
    };
    assert!(reopened.read(&changed).await.unwrap().is_none());

    let other = scope();
    let other_subject = format!(
        "{tenant}.model_access.v1.primary_completion.{session}.{}",
        other.invocation
    );
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(async_nats::header::NATS_MESSAGE_ID, other.event.to_string());
    headers.insert(
        trogon_decider_nats::TROGON_EVENT_TYPE,
        <wire::CompleteAssistantMessage as buffa::MessageName>::FULL_NAME,
    );
    js.publish_with_headers(other_subject, headers, record.payload.clone())
        .await
        .unwrap()
        .await
        .unwrap();
    assert!(matches!(
        reopened.read(&other).await,
        Err(SessionError::Authentication(_))
    ));
    let missing = scope();
    js.publish(
        format!(
            "{tenant}.model_access.v1.primary_completion.{session}.{}",
            missing.invocation
        ),
        record.payload,
    )
    .await
    .unwrap()
    .await
    .unwrap();
    assert!(matches!(
        reopened.read(&missing).await,
        Err(SessionError::SourceChanged)
    ));
    authority
        .kms()
        .set_admission(trogon_key_management::test_support::TestAdmission::Paused)
        .unwrap();
    assert!(matches!(
        reopened.read(&target).await,
        Err(SessionError::Authentication(_))
    ));
    assert!(reopened.stage(&scope(), command).await.is_err());
    assert_eq!(stream.get_info().await.unwrap().state.messages, 3);
}

#[tokio::test]
async fn journal_refuses_missing_weakened_and_replaced_streams() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let authority = Arc::new(history::sealing_authority(&tenant, PRIMARY_COMPLETIONS_STREAM));
    let open = || PrimaryCompletionJournal::open(&js, tenant.clone(), authority.clone());
    assert!(open().await.is_err());
    js.create_stream(config(&tenant)).await.unwrap();
    let original = open().await.unwrap();
    let other = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    assert!(
        PrimaryCompletionJournal::open(&js, other, authority.clone())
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
        original.read(&scope()).await,
        Err(SessionError::UnsupportedHistory)
    ));
    js.delete_stream(PRIMARY_COMPLETIONS_STREAM).await.unwrap();
    let replacement = js.create_stream(config(&tenant)).await.unwrap();
    assert!(matches!(
        original.stage(&scope(), b"command").await,
        Err(SessionError::SourceChanged)
    ));
    assert_eq!(replacement.get_info().await.unwrap().state.messages, 0);
}
