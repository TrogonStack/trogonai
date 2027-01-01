use std::time::Duration;

use async_nats::jetstream::{Context, stream::Config};
use buffa::Message;
use futures_util::StreamExt as _;
use nkeys::KeyPair;
use trogon_decider_nats::append_stream;
use trogon_decider_runtime::{Event, EventId, StreamPosition};
use trogon_nats::test_support::{JetStreamTestServer, confirm_subscribed};
use v1alpha1::provider_connection_event::Event as Case;

use super::*;
use crate::provider_connection::tests::{activated_event, registered_event, registration, revoked_event};

const PREFIX: &str = "model-access.events.provider-connections";

fn protected_stream() -> Config {
    Config {
        name: "PROVIDER_CONNECTION_HISTORY_TEST".into(),
        subjects: vec![format!("{PREFIX}.*.*")],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    }
}

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn encode<P: Message + MessageName>(ordinal: u8, payload: &P) -> Event {
    Event {
        id: format!("00000000-0000-0000-0000-{ordinal:012}")
            .parse::<EventId>()
            .unwrap(),
        r#type: P::FULL_NAME.to_owned(),
        content: payload.encode_to_vec(),
        headers: Default::default(),
    }
}

async fn append(
    js: &Context,
    subject: &StreamSubject,
    expected: Option<StreamPosition>,
    event: Event,
) -> StreamPosition {
    append_stream(
        js,
        subject.clone(),
        Some(expected.map_or(0, StreamPosition::as_u64)),
        &[event],
    )
    .await
    .unwrap()
}

fn lifecycle(state: &ProviderConnectionState) -> Option<v1alpha1::ProviderConnectionLifecycle> {
    let state_v1::state::State::Present(connection) = state.state.as_ref()? else {
        return None;
    };
    connection.lifecycle.as_known()
}

#[test]
fn rejects_history_with_removal_or_another_subject_scope() {
    let scope = SubjectScope::new(PREFIX).unwrap();
    let protected = protected_stream();
    verify_stream_config(&protected, &scope).unwrap();
    assert!(matches!(
        verify_stream_config(
            &Config {
                allow_rollup: true,
                ..protected.clone()
            },
            &scope,
        ),
        Err(ProviderConnectionHistoryError::Protection(_))
    ));
    assert!(matches!(
        verify_stream_config(
            &Config {
                subjects: vec![format!("{PREFIX}.>")],
                ..protected
            },
            &scope,
        ),
        Err(ProviderConnectionHistoryError::Topology)
    ));
}

#[tokio::test]
async fn reads_only_the_tenants_history_and_observes_the_next_revocation() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = js.create_stream(protected_stream()).await.unwrap();
    let reader = ProviderConnectionHistory::new(stream, PREFIX).unwrap();
    let tenant_a = tenant();
    let tenant_b = tenant();
    let registration = registration();
    let connection_id = ProviderConnectionId::try_from(registration.id.as_option().unwrap()).unwrap();
    let subject = reader.subject(&tenant_a, &connection_id).unwrap();

    assert_eq!(
        reader.load(&tenant_a, &connection_id).await.unwrap(),
        ProviderConnectionState::default()
    );
    for id in ["*", ">", "nested.connection", "white space"] {
        assert!(matches!(
            reader.subject(&tenant_a, &ProviderConnectionId::parse(id).unwrap()),
            Err(ProviderConnectionHistoryError::InvalidConnectionToken)
        ));
    }

    let Some(Case::Registered(registered)) = registered_event(&registration).event else {
        panic!("registration fixture must be a registered event");
    };
    let Some(Case::Activated(activated)) = activated_event(&registration).event else {
        panic!("activation fixture must be an activated event");
    };
    let Some(Case::Revoked(revoked)) = revoked_event(&registration).event else {
        panic!("revocation fixture must be a revoked event");
    };

    let first = append(&js, &subject, None, encode(1, registered.as_ref())).await;
    let second = append(&js, &subject, Some(first), encode(2, activated.as_ref())).await;
    assert_eq!(
        lifecycle(&reader.load(&tenant_a, &connection_id).await.unwrap()),
        Some(v1alpha1::ProviderConnectionLifecycle::Active)
    );
    assert_eq!(
        reader.load(&tenant_b, &connection_id).await.unwrap(),
        ProviderConnectionState::default()
    );

    append(&js, &subject, Some(second), encode(3, revoked.as_ref())).await;
    assert_eq!(
        lifecycle(&reader.load(&tenant_a, &connection_id).await.unwrap()),
        Some(v1alpha1::ProviderConnectionLifecycle::Revoked)
    );

    let other_id = ProviderConnectionId::parse("another-connection").unwrap();
    let other_subject = reader.subject(&tenant_a, &other_id).unwrap();
    append(&js, &other_subject, None, encode(4, registered.as_ref())).await;
    assert!(matches!(
        reader.load(&tenant_a, &other_id).await,
        Err(ProviderConnectionHistoryError::ConnectionMismatch)
    ));
}

#[tokio::test]
async fn rejects_a_snapshot_when_revocation_commits_during_replay() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = js.create_stream(protected_stream()).await.unwrap();
    let reader = ProviderConnectionHistory::new(stream, PREFIX).unwrap();
    let tenant = tenant();
    let registration = registration();
    let connection = ProviderConnectionId::try_from(registration.id.as_option().unwrap()).unwrap();
    let subject = reader.subject(&tenant, &connection).unwrap();
    let Some(Case::Registered(registered)) = registered_event(&registration).event else {
        panic!("registration fixture must be a registered event");
    };
    let Some(Case::Activated(activated)) = activated_event(&registration).event else {
        panic!("activation fixture must be an activated event");
    };
    let Some(Case::Revoked(revoked)) = revoked_event(&registration).event else {
        panic!("revocation fixture must be a revoked event");
    };
    let registered = append(&js, &subject, None, encode(1, registered.as_ref())).await;
    let activated = append(&js, &subject, Some(registered), encode(2, activated.as_ref())).await;

    let client = server.client().await;
    let api_prefix = "HISTORY_REPLAY_TEST.API";
    let mut requests = client.subscribe(format!("{api_prefix}.>")).await.unwrap();
    confirm_subscribed(&client).await.unwrap();
    let last_message_api = format!("{api_prefix}.STREAM.MSG.GET.{}", protected_stream().name);
    let proxy = async {
        let mut position_reads = 0;
        loop {
            let request = requests.next().await.expect("the replay proxy remains subscribed");
            if request.subject.as_str() == last_message_api {
                let query: serde_json::Value = serde_json::from_slice(&request.payload).unwrap();
                assert_eq!(query["last_by_subj"], subject.as_str());
                position_reads += 1;
                if position_reads == 2 {
                    append(&js, &subject, Some(activated), encode(3, revoked.as_ref())).await;
                }
            }
            let suffix = request.subject.as_str().strip_prefix(api_prefix).unwrap();
            let destination = format!("$JS.API{suffix}");
            let reply = request.reply.expect("JetStream API requests carry a reply subject");
            match request.headers {
                Some(headers) => client
                    .publish_with_reply_and_headers(destination, reply, headers, request.payload)
                    .await
                    .unwrap(),
                None => client
                    .publish_with_reply(destination, reply, request.payload)
                    .await
                    .unwrap(),
            }
            if position_reads == 2 {
                break position_reads;
            }
        }
    };
    let load = async {
        let context = async_nats::jetstream::with_prefix(client.clone(), api_prefix);
        let proxied = context.get_stream(protected_stream().name).await.unwrap();
        ProviderConnectionHistory::new(proxied, PREFIX)
            .unwrap()
            .load(&tenant, &connection)
            .await
    };
    let (loaded, position_reads) = tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(load, proxy) })
        .await
        .expect("history replay and its scoped proxy finish within the test deadline");
    assert_eq!(position_reads, 2);
    assert!(
        matches!(loaded, Err(ProviderConnectionHistoryError::Changed)),
        "replay must reject a snapshot whose final position changed"
    );
    assert_eq!(
        lifecycle(&reader.load(&tenant, &connection).await.unwrap()),
        Some(v1alpha1::ProviderConnectionLifecycle::Revoked)
    );
}
