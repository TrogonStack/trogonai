use std::num::NonZeroU32;
use std::time::Duration;

use async_nats::jetstream::kv;
use futures_util::StreamExt as _;
use nkeys::KeyPair;
use trogon_connector_control::admin::{AdminContext, AdminNamespace};
use trogon_connector_control::authorization_attempts::callback_gateway::{
    BrowserBindingKey, BrowserCookie, InitiatorBindingKeys,
};
use trogon_connector_control::consent_control::{ConsentTrustContext as _, browser::BrowserConsentTrust};
use trogon_nats::{NatsAuth, NatsTls, test_support::JetStreamTestServer};
use trogonai_proto::connections::authorization_attempts::v1alpha1::AuthorizationAttemptPhase;
use trogonai_proto::connections::resources::v1alpha1::AuthorizationAttemptResourceName;

use super::*;
use crate::console::oauth::config::AdditionalProvider;

const ENDPOINT: &str = "https://identity.example.org/authorize";
const CALLBACK: &str = "https://console.example/auth/provider/callback";

fn receipt(
    mutation: &rpc::ControlMutation,
    action: ControlAction,
    resource: &ConnectionResourceName,
) -> rpc::ControlRequestRecord {
    rpc::ControlRequestRecord {
        action: action.into(),
        phase: rpc::ControlRequestPhase::Committed.into(),
        request_id: mutation.request_id.clone(),
        connection: resource.clone().into(),
        resource_parent: parent().into(),
        accepted_at: mutation.issued_at.clone(),
        ..Default::default()
    }
}

pub(in crate::console::oauth) fn consent(
    mutation: &rpc::ControlMutation,
    key: &ConsentMutationKey,
    resource: &ConnectionResourceName,
) -> rpc::ConsentStart {
    let attempt = AuthorizationAttemptResourceName {
        resource_parent: parent().into(),
        attempt_id: key.attempt_id().into(),
    };
    let expires = Timestamp {
        seconds: now().unwrap() + 600,
        ..Default::default()
    };
    let action = if key.action == ConsentAction::StartConnect {
        ControlAction::StartConnect
    } else {
        ControlAction::Reconnect
    };
    let mut committed = receipt(mutation, action, resource);
    let mut url = Url::parse(ENDPOINT).unwrap();
    url.query_pairs_mut()
        .append_pair("client_id", "public")
        .append_pair("response_type", "code")
        .append_pair("state", "opaque")
        .append_pair("redirect_uri", CALLBACK)
        .append_pair("code_challenge_method", "S256")
        .append_pair("code_challenge", &"a".repeat(43));
    committed.authorization_attempt = attempt.clone().into();
    rpc::ConsentStart {
        receipt: committed.into(),
        status: rpc::AuthorizationStatus {
            resource: attempt.into(),
            connection: resource.clone().into(),
            resource_parent: parent().into(),
            phase: AuthorizationAttemptPhase::AwaitingConsent.into(),
            expires_at: expires.clone().into(),
            stream_revision: 1,
            observed_at: mutation.issued_at.clone(),
            ..Default::default()
        }
        .into(),
        redirect: rpc::BrowserAuthorizationRedirect {
            authorization_url: url.to_string(),
            expires_at: expires.into(),
        }
        .into(),
    }
}

async fn respond(
    client: async_nats::Client,
    mut requests: async_nats::Subscriber,
    tenant: String,
    trust: BrowserConsentTrust,
    digest: BrowserBindingDigest,
) {
    let caller = AdminContext {
        namespace: AdminNamespace::Tenant(tenant.clone()),
        principal: "alice".to_owned(),
    };
    let subject = format!("{tenant}.connections.v1.person.alice.ConnectionControlService");
    let start = requests.next().await.unwrap();
    assert_eq!(start.subject.as_str(), format!("{subject}.StartConnect"));
    let request = rpc::StartConnectRequest::decode_from_slice(&start.payload).unwrap();
    assert_eq!(request.parent.as_option(), Some(&parent()));
    assert_eq!(request.target.connector_release.as_option(), Some(&release()));
    let trusted = trust
        .establish_request(&caller, &parent(), BrowserMutation::Connect(&request))
        .await
        .unwrap();
    assert_eq!(trusted.browser.browser_binding_digest, digest);
    let context = ConsentContext {
        tenant,
        principal: caller.principal.clone(),
    };
    let key = ConsentMutationKey::new(
        &context,
        ConsentAction::StartConnect,
        &parent(),
        &request.mutation.request_id.value,
    );
    let resource = ConnectionResourceName {
        resource_parent: parent().into(),
        connection_id: key.new_connection_id().unwrap().into(),
    };
    let reply = rpc::StartConnectResponse {
        consent: consent(&request.mutation, &key, &resource).into(),
    };
    client
        .publish(start.reply.unwrap(), reply.encode_to_vec().into())
        .await
        .unwrap();

    let mut status = rpc::ConnectionStatus {
        resource: resource.clone().into(),
        resource_parent: parent().into(),
        lifecycle: ConnectionLifecycle::Active.into(),
        stream_revision: 2,
        authorization_generation: Some(1),
        connector_id: types::ConnectorId {
            value: "test".to_owned(),
        }
        .into(),
        observed_at: request.mutation.issued_at.clone(),
        ..Default::default()
    };
    // Read current, read before reconnect, then read before stale and valid
    // disconnect. A mutation at a stale revision violates this sequence.
    for step in 0..4 {
        let read = requests.next().await.unwrap();
        assert_eq!(read.subject.as_str(), format!("{subject}.GetConnectionStatus"));
        let query = rpc::GetConnectionStatusRequest::decode_from_slice(&read.payload).unwrap();
        assert_eq!(query.resource.as_option(), Some(&resource));
        let reply = rpc::GetConnectionStatusResponse {
            status: status.clone().into(),
        };
        client
            .publish(read.reply.unwrap(), reply.encode_to_vec().into())
            .await
            .unwrap();
        if step == 1 {
            let reconnect = requests.next().await.unwrap();
            assert_eq!(reconnect.subject.as_str(), format!("{subject}.Reconnect"));
            let request = rpc::ReconnectRequest::decode_from_slice(&reconnect.payload).unwrap();
            assert_eq!(request.resource.as_option(), Some(&resource));
            assert_eq!(request.mutation.expected_revision, Some(2));
            assert_eq!(request.expected_authorization_generation, 1);
            let trusted = trust
                .establish_request(&caller, &parent(), BrowserMutation::Reconnect(&request))
                .await
                .unwrap();
            assert_ne!(trusted.browser.browser_binding_digest, digest);
            let key = ConsentMutationKey::new(
                &context,
                ConsentAction::Reconnect,
                &parent(),
                &request.mutation.request_id.value,
            );
            let reply = rpc::ReconnectResponse {
                consent: consent(&request.mutation, &key, &resource).into(),
            };
            client
                .publish(reconnect.reply.unwrap(), reply.encode_to_vec().into())
                .await
                .unwrap();
        }
    }
    let write = requests.next().await.unwrap();
    assert_eq!(write.subject.as_str(), format!("{subject}.Disconnect"));
    let disconnect = rpc::DisconnectRequest::decode_from_slice(&write.payload).unwrap();
    assert_eq!(disconnect.resource.as_option(), Some(&resource));
    assert_eq!(disconnect.mutation.expected_revision, Some(2));
    status.lifecycle = ConnectionLifecycle::Revoked.into();
    status.stream_revision = 3;
    let reply = rpc::DisconnectResponse {
        receipt: receipt(&disconnect.mutation, ControlAction::Disconnect, &resource).into(),
        status: status.into(),
    };
    client
        .publish(write.reply.unwrap(), reply.encode_to_vec().into())
        .await
        .unwrap();
    client.flush().await.unwrap();
}

#[tokio::test]
async fn personal_consent_reads_its_own_link_and_refuses_stale_disconnect() {
    exercise_consent(false).await;
}

#[tokio::test]
async fn consent_routes_to_the_selected_provider_and_recovers_its_slot() {
    exercise_consent(true).await;
}

async fn exercise_consent(multiple: bool) {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: BROWSER_PROOFS_BUCKET.to_owned(),
            max_age: Duration::from_secs(600),
            ..Default::default()
        })
        .await
        .unwrap();
    js.create_key_value(kv::Config {
        bucket: constants::PERSONAL_LINKS_BUCKET.to_owned(),
        ..Default::default()
    })
    .await
    .unwrap();
    let trust = BrowserConsentTrust::new(
        BrowserRegistry::new(bucket).unwrap(),
        InitiatorBindingKeys::new(1, [1; 32]).unwrap(),
        NonZeroU32::new(1).unwrap(),
    );
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let config = NatsConfig::new(vec![server.address().to_owned()], NatsAuth::None).with_tls(NatsTls::Disabled);
    let mut first = release();
    let mut endpoint = ENDPOINT;
    if multiple {
        first
            .resource_parent
            .get_or_insert_default()
            .connector_id
            .get_or_insert_default()
            .value = "another".into();
        endpoint = "https://another.example/authorize";
    }
    let mut control = Control::new(
        tenant.clone(),
        config,
        "project".to_owned(),
        first,
        Url::parse(endpoint).unwrap(),
        CALLBACK.to_owned(),
    )
    .unwrap();
    let client = server.client().await;
    let requests = client.subscribe(format!("{tenant}.connections.v1.>")).await.unwrap();
    client.flush().await.unwrap();
    let digest = BrowserBindingKey::generate()
        .unwrap()
        .digest(BrowserCookie::generate().unwrap().value());
    let responder = tokio::spawn(respond(client, requests, tenant.to_string(), trust, digest.clone()));
    let alice = SubjectPrincipal::from_tokens("person", "alice").unwrap();
    let bob = SubjectPrincipal::from_tokens("person", "bob").unwrap();
    let profiles = if multiple {
        let mut profiles = Profiles::new("Personal".into(), Vec::new()).unwrap();
        control.name_primary(&mut profiles, "Primary".into()).unwrap();
        let policy = format!(
            r#"
            provider = "Second"
            accounts = [{{ slot = "work", label = "Personal" }}]
            connector_id = "test"
            release_id = "one"
            definition_digest = "{}"
            authorization_endpoint = "{ENDPOINT}"
            "#,
            "01".repeat(32)
        );
        for invalid in [
            policy.replace("https://", "http://"),
            policy.replace("test", "another"),
            policy.replace("work", "default"),
            policy.replace("Second", "Primary"),
        ] {
            assert!(
                toml::from_str::<AdditionalProvider>(&invalid)
                    .unwrap()
                    .install(&mut control, &mut profiles)
                    .is_err()
            );
        }
        toml::from_str::<AdditionalProvider>(&policy)
            .unwrap()
            .install(&mut control, &mut profiles)
            .unwrap();
        profiles
    } else {
        crate::console::oauth::tests::test_profiles()
    };
    assert_eq!(control.multiple_providers(), multiple);
    let work = profiles.select(Some("work")).unwrap();
    let personal = profiles.select(None).unwrap();
    assert_eq!(
        control.authorization_origin(work).unwrap(),
        "https://identity.example.org"
    );
    assert_eq!(
        control.authorization_origin(personal).unwrap(),
        if multiple {
            "https://another.example"
        } else {
            "https://identity.example.org"
        }
    );
    let started = control.begin(&alice, work, None, digest).await.unwrap();
    assert!(control.current(&alice, personal).await.unwrap().is_none());
    assert_eq!(
        control.disconnect(&alice, personal, &started.connection_id, 2).await,
        Err(Error::Denied)
    );
    assert_eq!(
        control
            .returned_profile(&alice, &profiles, &started.connection_id)
            .await
            .unwrap()
            .slot(),
        "work"
    );
    assert!(matches!(
        control.returned_profile(&bob, &profiles, &started.connection_id).await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        control.returned_profile(&alice, &profiles, "unlinked").await,
        Err(Error::Denied)
    ));
    let current = control.current(&alice, work).await.unwrap().unwrap();
    assert_eq!(current.resource.connection_id.value, started.connection_id);
    let next_digest = BrowserBindingKey::generate()
        .unwrap()
        .digest(BrowserCookie::generate().unwrap().value());
    let again = control
        .begin(&alice, work, Some((&started.connection_id, 2)), next_digest)
        .await
        .unwrap();
    assert_eq!(again.connection_id, started.connection_id);
    assert!(control.current(&bob, work).await.unwrap().is_none());
    assert_eq!(
        control.disconnect(&bob, work, &started.connection_id, 2).await,
        Err(Error::Denied)
    );
    assert_eq!(
        control.disconnect(&alice, work, &started.connection_id, 1).await,
        Err(Error::Conflict)
    );
    control
        .disconnect(&alice, work, &started.connection_id, 2)
        .await
        .unwrap();
    responder.await.unwrap();
}
