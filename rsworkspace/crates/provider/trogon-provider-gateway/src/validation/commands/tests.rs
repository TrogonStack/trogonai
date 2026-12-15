use super::*;
use nkeys::KeyPair;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secrets_client::TenantAccount;

fn caller() -> Caller {
    Caller {
        tenant: TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap(),
        person: SubjectPrincipal::from_tokens("person", "alice").unwrap(),
    }
}

fn config() -> Config {
    Config {
        name: STREAM.into(),
        subjects: vec![SUBJECTS.into()],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    }
}

fn command() -> (CommandId, Request) {
    let id = CommandId::new(uuid::Uuid::new_v4());
    (
        id,
        Request {
            parent_node_id: "project".into(),
            connection_id: "connection".into(),
            command_id: id.to_string(),
            expected_revision: 9,
        },
    )
}

#[test]
fn commands_must_survive_restarts_and_cannot_be_evicted() {
    assert!(protected(&config()));
    assert!(!protected(&Config {
        deny_purge: false,
        ..config()
    }));
    assert!(!protected(&Config {
        max_messages_per_subject: 1,
        ..config()
    }));
    assert!(!protected(&Config {
        subjects: vec!["other.*.*".into()],
        ..config()
    }));
}

#[tokio::test]
async fn retries_never_take_over_a_started_command_or_repeat_a_failed_probe() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = js.create_stream(config()).await.unwrap();
    let ledger = Commands::open(&js).await.unwrap();
    let caller = caller();
    let (id, request) = command();
    let (started, ready) = tokio::sync::oneshot::channel();
    let probe = ledger.once(&caller, id, &request, async |_| {
        started.send(()).unwrap();
        std::future::pending().await
    });
    tokio::select! {
        result=probe=>panic!("unexpected probe outcome: {}",result.is_ok()),
        signal=ready=>signal.unwrap(),
    }
    let reopened = Commands::open(&js).await.unwrap();
    let unexpected = async |_: &mut Claim<'_>| panic!("duplicate probe");
    assert!(reopened.once(&caller, id, &request, unexpected).await.is_err());
    let (failed, request) = command();
    assert!(
        ledger
            .once(&caller, failed, &request, async |_| { Err(ineligible()) })
            .await
            .is_err()
    );
    assert!(reopened.once(&caller, failed, &request, unexpected).await.is_err());
    assert_eq!(stream.get_info().await.unwrap().state.messages, 3);
}

#[tokio::test]
async fn only_one_concurrent_delivery_can_probe_and_recovery_requires_identical_scope() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = js.create_stream(config()).await.unwrap();
    let ledger = Commands::open(&js).await.unwrap();
    let other = Commands::open(&js).await.unwrap();
    let caller = caller();
    let (id, request) = command();
    let calls = std::cell::Cell::new(0);
    let probe = async |claim: &mut Claim<'_>| {
        calls.set(calls.get() + 1);
        let id = ProviderValidationId::parse("a".repeat(64)).unwrap();
        claim.link(id.clone()).await?;
        Ok(id)
    };
    let (one, two) = tokio::join!(
        ledger.once(&caller, id, &request, probe),
        other.once(&caller, id, &request, probe)
    );
    assert!(one.is_ok() || two.is_ok());
    assert!(other.once(&caller, id, &request, probe).await.is_ok());
    let changed = Request {
        expected_revision: 10,
        ..request.clone()
    };
    assert!(other.once(&caller, id, &changed, probe).await.is_err());
    let wrong = Caller {
        tenant: caller.tenant.clone(),
        person: SubjectPrincipal::from_tokens("person", "bob").unwrap(),
    };
    assert!(other.once(&wrong, id, &request, probe).await.is_err());
    assert_eq!(calls.get(), 1);
    assert_eq!(stream.get_info().await.unwrap().state.messages, 3);
}
