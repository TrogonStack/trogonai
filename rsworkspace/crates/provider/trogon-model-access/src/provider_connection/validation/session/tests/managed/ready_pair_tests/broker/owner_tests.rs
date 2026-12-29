//! Broker permission probes for the least-privilege Session RPC owner identity.

use std::time::Duration;

use async_nats::ServerError;
use futures_util::StreamExt as _;
use nkeys::KeyPair;
use tokio::sync::mpsc::{self, Receiver};
use trogon_nats::{NKeySeed, NatsAuth, NatsTls};

use super::{Broker, READY_PERSON};

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

async fn owner_with_errors(broker: &Broker) -> (async_nats::Client, Receiver<ServerError>) {
    let seed = NKeySeed::parse(&broker.owner.seed().expect("owner seed")).expect("owner seed");
    let (send, errors) = mpsc::channel(8);
    let client = broker
        .server
        .connect_options(NatsAuth::NKey(seed))
        .await
        .expect("TLS setup")
        .event_callback(move |event| {
            let send = send.clone();
            async move {
                if let async_nats::Event::ServerError(error) = event {
                    let _ = send.try_send(error);
                }
            }
        })
        .connect(broker.server.address())
        .await
        .expect("owner connect");
    assert!(client.server_info().tls_required);
    (client, errors)
}

async fn denied_publish(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) {
    client
        .publish(subject.to_owned(), vec![1].into())
        .await
        .expect("local publish");
    client.flush().await.expect("flush");
    let error = tokio::time::timeout(PROBE_TIMEOUT, errors.recv())
        .await
        .expect("owner publish denial")
        .expect("broker denial");
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Publish to {subject:?}"))
    );
}

async fn denied_subscription(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) {
    let _subscription = client.subscribe(subject.to_owned()).await.expect("local subscribe");
    client.flush().await.expect("flush");
    let error = tokio::time::timeout(PROBE_TIMEOUT, errors.recv())
        .await
        .expect("owner subscribe denial")
        .expect("broker denial");
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Subscription to {subject:?}"))
    );
}

async fn allowed(client: &async_nats::Client, errors: &mut Receiver<ServerError>) {
    client.flush().await.expect("flush");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(errors.try_recv().is_err(), "owner must keep its Ready grants");
}

#[tokio::test]
async fn owner_config_serves_ready_person_and_denies_storage_and_cross_principal_use() {
    let broker = Broker::start().await;
    let config = broker.owner_config();
    assert_eq!(config.servers, vec![broker.server.address().to_owned()]);
    assert!(matches!(
        config.tls,
        Ok(NatsTls::Enabled {
            ca: Some(_),
            client_cert: None,
        })
    ));
    assert!(matches!(config.auth, NatsAuth::NKey(_)));
    assert_ne!(broker.owner.public_key(), broker.service.public_key());

    let tenant = &broker.account_id;
    let other = KeyPair::new_account().public_key();
    let turn = format!("{tenant}.model_access.v1.{READY_PERSON}.ProviderSessionService.RunSessionTurn");
    let inbox = format!("_INBOX.{tenant}.{READY_PERSON}.connection.owner-probe");
    let other_turn = format!("{tenant}.model_access.v1.person.other.ProviderSessionService.RunSessionTurn");
    let other_inbox = format!("_INBOX.{tenant}.person.other.connection.owner-probe");

    let (owner, mut errors) = owner_with_errors(&broker).await;
    let service = broker.service().await;

    let mut requests = owner.subscribe(turn.clone()).await.expect("Ready turn subscribe");
    let discovery = owner
        .subscribe("$SRV.PING.ProviderSessionService")
        .await
        .expect("micro discovery subscribe");
    allowed(&owner, &mut errors).await;

    let mut replies = service.subscribe(inbox.clone()).await.expect("Ready inbox");
    service
        .publish_with_reply(turn.clone(), inbox.clone(), vec![3].into())
        .await
        .expect("request");
    let request = tokio::time::timeout(PROBE_TIMEOUT, requests.next())
        .await
        .expect("Ready turn delivery")
        .expect("Ready turn message");
    assert_eq!(request.payload.as_ref(), &[3]);
    owner
        .publish(request.reply.expect("reply subject"), vec![7].into())
        .await
        .expect("Ready reply");
    let reply = tokio::time::timeout(PROBE_TIMEOUT, replies.next())
        .await
        .expect("Ready reply delivery")
        .expect("Ready reply message");
    assert_eq!(reply.payload.as_ref(), &[7]);
    allowed(&owner, &mut errors).await;

    denied_subscription(&owner, &mut errors, &other_turn).await;
    denied_subscription(&owner, &mut errors, &turn.replace(tenant, &other)).await;
    denied_publish(&owner, &mut errors, &inbox.replace(tenant, &other)).await;
    denied_publish(&owner, &mut errors, &other_inbox).await;
    denied_publish(&owner, &mut errors, "$KV.TEAM_SESSIONS.owner-probe").await;
    denied_publish(&owner, &mut errors, "$KV.TEAM_SESSION_ASSIGNMENTS.owner-probe").await;

    drop(discovery);
    drop(requests);
    drop(replies);
    drop(owner);
    drop(service);
    drop(broker);
}
