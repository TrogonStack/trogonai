use async_nats::jetstream::stream::Config;
use buffa::EnumValue;
use trogon_credential_domain::CredentialOwnerId;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_proto::model_access::provider_credentials::v1alpha1::ProviderCredentialIdentityVersion;

use super::*;
use crate::fixtures::{OWNER, tenant};
use crate::provider_key::{Plan, ProviderEndpoint};

fn slot() -> (TenantAccount, CredentialKey) {
    plan().identity().unwrap()
}

fn plan() -> Plan {
    Plan::from_approval(
        tenant().as_str(),
        OWNER,
        &"A".repeat(43),
        ProviderEndpoint::BedrockUsEast1,
    )
}

#[test]
fn replay_requires_exact_order_id_payload_type_owner_tenant_slot_and_version() {
    let plan = plan();
    let (account, key) = plan.identity().unwrap();
    let expected = SlotEvents::new(&account, &key).unwrap();
    let record = |event: &Event, sequence| StreamEvent {
        event: event.clone(),
        stream_id: expected.subject.to_string(),
        stream_position: StreamPosition::try_new(sequence).unwrap(),
        recorded_at: std::time::UNIX_EPOCH.into(),
    };
    let request = record(&expected.requested(Some(&plan.origin())), 1);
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

#[test]
fn a_reservation_records_an_origin_that_derives_its_own_credential() {
    let plan = plan();
    let (account, key) = plan.identity().unwrap();
    let slot = SlotEvents::new(&account, &key).unwrap();
    let canonical = slot.requested(Some(&plan.origin()));
    assert!(slot.reserves(&canonical));
    // Slots reserved before the origin was recorded stay readable.
    assert!(slot.reserves(&slot.requested(None)));

    let recorded = ProviderCredentialWriteRequested::decode_from_slice(&canonical.content).unwrap();
    for tampered in [
        ProviderCredentialWriteRequested {
            provider_id: Some("openai".to_owned()),
            ..recorded.clone()
        },
        ProviderCredentialWriteRequested {
            base_url: Some("https://example.com".to_owned()),
            ..recorded.clone()
        },
        ProviderCredentialWriteRequested {
            secret_ref: Some(format!("{}E", "A".repeat(42))),
            ..recorded.clone()
        },
        ProviderCredentialWriteRequested {
            secret_ref: Some("not a reference".to_owned()),
            ..recorded.clone()
        },
        ProviderCredentialWriteRequested {
            secret_ref: None,
            ..recorded.clone()
        },
        ProviderCredentialWriteRequested {
            identity_version: None,
            ..recorded.clone()
        },
        ProviderCredentialWriteRequested {
            identity_version: Some(
                ProviderCredentialIdentityVersion::PROVIDER_CREDENTIAL_IDENTITY_VERSION_UNSPECIFIED.into(),
            ),
            ..recorded.clone()
        },
        ProviderCredentialWriteRequested {
            identity_version: Some(EnumValue::from(99)),
            ..recorded
        },
    ] {
        let mut event = canonical.clone();
        event.content = tampered.encode_to_vec();
        assert!(!slot.reserves(&event), "{tampered:?}");
    }
}

/// Changing the derivation would strand every enrolled provider key.
#[test]
fn the_credential_id_of_an_origin_is_pinned() {
    let account = TenantAccount::parse("ABMGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMC4H").unwrap();
    let owner = CredentialOwnerId::new(OWNER).unwrap();
    let origin = plan().origin();
    assert_eq!(
        origin.credential_id(&account, &owner).unwrap().to_string(),
        "34a08c6e-ed65-5955-bbe6-80ac67d78335"
    );
    for moved_boundary in [
        SlotOrigin {
            provider_id: "bedrock\0".to_owned(),
            ..origin.clone()
        },
        SlotOrigin {
            base_url: "\0".to_owned(),
            ..origin
        },
    ] {
        assert!(matches!(
            moved_boundary.credential_id(&account, &owner),
            Err(Error::Plan)
        ));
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
