use async_nats::jetstream::stream::Config;
use trogon_nats::test_support::JetStreamTestServer;

use super::*;
use crate::fixtures::{OWNER, tenant};
use crate::provider_key::{Plan, ProviderEndpoint};

fn slot() -> (TenantAccount, CredentialKey) {
    Plan::from_approval(
        tenant().as_str(),
        OWNER,
        &"A".repeat(43),
        ProviderEndpoint::BedrockUsEast1,
    )
    .identity()
    .unwrap()
}

#[test]
fn replay_requires_exact_order_id_payload_type_owner_tenant_slot_and_version() {
    let (account, key) = slot();
    let expected = SlotEvents::new(&account, &key).unwrap();
    let record = |event: &Event, sequence| StreamEvent {
        event: event.clone(),
        stream_id: expected.subject.to_string(),
        stream_position: StreamPosition::try_new(sequence).unwrap(),
        recorded_at: std::time::UNIX_EPOCH.into(),
    };
    let request = record(&expected.requested, 1);
    let activation = record(&expected.activated, 5);
    assert!(matches!(
        expected.fold(std::slice::from_ref(&request)),
        Ok(State::Pending)
    ));
    let valid = [request.clone(), activation.clone()];
    assert!(matches!(expected.fold(&valid), Ok(State::Active)));
    for invalid in [
        vec![],
        vec![activation.clone()],
        vec![activation.clone(), request.clone()],
        vec![request.clone(), record(&expected.activated, 1)],
        vec![request.clone(), activation.clone(), activation.clone()],
    ] {
        assert!(matches!(expected.fold(&invalid), Err(Error::History)));
    }
    for index in [0, 1] {
        let mut changed = valid.clone();
        changed[index].event.r#type.push_str(".unexpected");
        assert!(matches!(expected.fold(&changed), Err(Error::History)));
        let mut changed = valid.clone();
        changed[index].event.id = valid[1 - index].event.id;
        assert!(matches!(expected.fold(&changed), Err(Error::History)));
        let mut changed = valid.clone();
        changed[index].event.content.push(0xff);
        assert!(matches!(expected.fold(&changed), Err(Error::History)));
    }
    let activated = ProviderCredentialActivated::decode_from_slice(&activation.event.content).unwrap();
    for foreign in [
        ProviderCredentialActivated {
            owner_id: "other".to_owned(),
            ..activated.clone()
        },
        ProviderCredentialActivated {
            credential_id: slot().1.credential_id().to_string(),
            ..activated.clone()
        },
        ProviderCredentialActivated {
            tenant: tenant().to_string(),
            ..activated.clone()
        },
        ProviderCredentialActivated {
            version: 2,
            ..activated
        },
    ] {
        let mut changed = valid.clone();
        changed[1].event.content = foreign.encode_to_vec();
        assert!(matches!(expected.fold(&changed), Err(Error::History)));
    }
}

#[tokio::test]
async fn missing_unprotected_misrouted_and_replaced_streams_are_rejected() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let context = server.jetstream().await;
    assert!(matches!(History::open(context.clone()).await, Err(Error::History)));
    let config = Config {
        name: STREAM.to_owned(),
        subjects: vec![SUBJECTS.to_owned()],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    };
    for invalid in [
        Config {
            deny_purge: false,
            ..config.clone()
        },
        Config {
            subjects: vec!["model-access.events.other.>".to_owned()],
            ..config.clone()
        },
    ] {
        context.create_stream(invalid).await.unwrap();
        assert!(matches!(History::open(context.clone()).await, Err(Error::History)));
        context.delete_stream(STREAM).await.unwrap();
    }
    context.create_stream(config.clone()).await.unwrap();
    let history = History::open(context.clone()).await.unwrap();
    context.delete_stream(STREAM).await.unwrap();
    context.create_stream(config).await.unwrap();
    let (account, key) = slot();
    assert!(matches!(
        history.active_version(&account, &key).await,
        Err(Error::History)
    ));
}
