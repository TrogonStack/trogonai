use async_nats::jetstream::{publish::PublishAck, stream::Config};
use nkeys::KeyPair;
use trogon_nats::test_support::JetStreamTestServer;

use super::*;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn config() -> Config {
    Config {
        name: PRIMARY_INVOCATIONS_STREAM.into(),
        subjects: vec![PRIMARY_INVOCATIONS_SUBJECTS.into()],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    }
}

#[test]
fn only_a_first_write_acknowledged_by_the_expected_stream_can_dispatch() {
    let ack = PublishAck {
        stream: PRIMARY_INVOCATIONS_STREAM.into(),
        sequence: 1,
        ..Default::default()
    };
    for outcome in [
        PublishOutcome::AckTimedOut(ACK_TIMEOUT),
        PublishOutcome::Published(PublishAck {
            duplicate: true,
            ..ack.clone()
        }),
        PublishOutcome::Published(PublishAck {
            sequence: 0,
            ..ack.clone()
        }),
        PublishOutcome::Published(PublishAck {
            stream: "OTHER".into(),
            ..ack.clone()
        }),
    ] {
        assert!(matches!(
            require_first_write(outcome),
            Err(GrantError::ClaimUnconfirmed)
        ));
    }
    require_first_write(PublishOutcome::Published(ack)).unwrap();
}

#[tokio::test]
async fn independent_clients_share_per_tenant_claims_across_reopens() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = js.create_stream(config()).await.unwrap();
    let account = tenant();
    let id = Uuid::new_v4();
    {
        let first = PrimaryInvocationLedger::open(&js).await.unwrap();
        let second = PrimaryInvocationLedger::open(&server.jetstream().await).await.unwrap();
        let result = tokio::join!(first.claim(&account, id), second.claim(&account, id));
        assert!(matches!(
            result,
            (Ok(()), Err(GrantError::Replay)) | (Err(GrantError::Replay), Ok(()))
        ));
    }
    let reopened = PrimaryInvocationLedger::open(&server.jetstream().await).await.unwrap();
    assert!(matches!(reopened.claim(&account, id).await, Err(GrantError::Replay)));
    let subject = format!("model-access.invocations.primary.{account}.{id}");
    let record = stream.get_last_raw_message_by_subject(&subject).await.unwrap();
    assert_eq!(record.payload.as_ref(), b"claimed");
    reopened.claim(&tenant(), id).await.unwrap();
    assert_eq!(stream.get_info().await.unwrap().state.messages, 2);
}

#[tokio::test]
async fn missing_weakened_or_replaced_history_denies_claims() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    assert!(PrimaryInvocationLedger::open(&js).await.is_err());
    assert!(js.get_stream(PRIMARY_INVOCATIONS_STREAM).await.is_err());
    let stream = js.create_stream(config()).await.unwrap();
    let ledger = PrimaryInvocationLedger::open(&js).await.unwrap();
    let account = tenant();
    let id = Uuid::new_v4();
    js.update_stream(Config {
        max_age: Duration::from_secs(60),
        ..config()
    })
    .await
    .unwrap();
    assert!(PrimaryInvocationLedger::open(&js).await.is_err());
    assert!(matches!(ledger.claim(&account, id).await, Err(GrantError::Unavailable)));
    assert_eq!(stream.get_info().await.unwrap().state.messages, 0);
    js.delete_stream(PRIMARY_INVOCATIONS_STREAM).await.unwrap();
    let replacement = js.create_stream(config()).await.unwrap();
    assert!(matches!(ledger.claim(&account, id).await, Err(GrantError::Unavailable)));
    assert_eq!(replacement.get_info().await.unwrap().state.messages, 0);
}
