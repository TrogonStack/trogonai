#![allow(clippy::unwrap_used)]

use trogonai_proto::connections::connections::v1alpha1::ConnectionLifecycle;

use super::*;

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".to_owned(),
        }
        .into(),
    }
}

fn context(person: &str) -> ConsentContext {
    ConsentContext {
        tenant: "tenant".to_owned(),
        principal: person.to_owned(),
    }
}

pub(in crate::console::oauth) fn release() -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "test".to_owned(),
            }
            .into(),
        }
        .into(),
        release_id: types::ConnectorReleaseId {
            value: "one".to_owned(),
        }
        .into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: vec![1; 32],
        }
        .into(),
    }
}

#[test]
fn a_copied_personal_link_cannot_select_the_original_persons_connection() {
    let alice = context("alice");
    let bob = context("bob");
    let request = Uuid::new_v4().to_string();
    let key = ConsentMutationKey::new(&alice, ConsentAction::StartConnect, &parent(), &request);
    let resource = links::resource(&alice, &parent(), request.as_bytes()).unwrap();
    assert_eq!(resource.connection_id.as_option(), key.new_connection_id().as_ref());
    assert_ne!(resource, links::resource(&bob, &parent(), request.as_bytes()).unwrap());
    assert_eq!(
        links::resource(&alice, &parent(), key.attempt_id().value.as_bytes()),
        Err(Error::Invalid)
    );
}

#[test]
fn authorization_requires_the_configured_endpoint_callback_state_and_pkce() {
    let endpoint = Url::parse("https://identity.example.org/authorize").unwrap();
    let callback = "https://console.example.org/auth/provider/callback";
    let raw = format!(
        "{endpoint}?client_id=public&response_type=code&state=opaque&redirect_uri={callback}&code_challenge_method=S256&code_challenge={}",
        "a".repeat(43)
    );
    assert_eq!(
        validation::authorize_url(&endpoint, callback, &raw).unwrap().as_str(),
        raw
    );
    for changed in [
        raw.replace("identity.", "other."),
        raw.replace("/authorize", "/other"),
        raw.replace("console.", "other."),
        raw.replace("state=opaque", "state="),
        raw.replace("S256", "plain"),
        format!("{raw}&state=another"),
        format!("{raw}#fragment"),
        format!("{raw}&code_verifier=unexpected"),
    ] {
        assert_eq!(
            validation::authorize_url(&endpoint, callback, &changed),
            Err(Error::Invalid)
        );
    }
}

#[test]
fn status_must_be_for_this_resource_and_have_a_generation_when_active() {
    let request = Uuid::new_v4().to_string();
    let resource = links::resource(&context("alice"), &parent(), request.as_bytes()).unwrap();
    let other = links::resource(&context("bob"), &parent(), request.as_bytes()).unwrap();
    let mut status = rpc::ConnectionStatus {
        resource: resource.clone().into(),
        resource_parent: parent().into(),
        stream_revision: 2,
        lifecycle: ConnectionLifecycle::Active.into(),
        authorization_generation: Some(1),
        connector_id: types::ConnectorId {
            value: "test".to_owned(),
        }
        .into(),
        ..Default::default()
    };
    assert_eq!(validation::status(&status, &resource, &release()), Ok(()));
    assert_eq!(validation::status(&status, &other, &release()), Err(Error::Invalid));
    status.authorization_generation = None;
    assert_eq!(validation::status(&status, &resource, &release()), Err(Error::Invalid));
    status.lifecycle = ConnectionLifecycle::Aborted.into();
    assert!(validation::terminal(&status));
    assert_eq!(validation::status(&status, &resource, &release()), Ok(()));
    status.connector_id = types::ConnectorId {
        value: "other".to_owned(),
    }
    .into();
    assert_eq!(validation::status(&status, &resource, &release()), Err(Error::Invalid));
}

pub(in crate::console::oauth) mod loopback_tests;

pub(in crate::console) async fn pin_verified_link(
    js: &jetstream::Context,
    tenant: &TenantAccount,
    person: &SubjectPrincipal,
    slot: &str,
) -> String {
    let store = js
        .create_key_value(jetstream::kv::Config {
            bucket: constants::PERSONAL_LINKS_BUCKET.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let context = ConsentContext {
        tenant: tenant.to_string(),
        principal: person.principal_id().as_str().to_owned(),
    };
    let request = Uuid::new_v4().to_string();
    let profiles = crate::console::oauth::tests::test_profiles();
    let link = Links::open(
        store,
        &context,
        &parent(),
        &release(),
        profiles.select(Some(slot)).unwrap(),
    )
    .await
    .unwrap();
    link.pin(&request).await.unwrap();
    links::resource(&context, &parent(), request.as_bytes())
        .unwrap()
        .connection_id
        .value
        .clone()
}
