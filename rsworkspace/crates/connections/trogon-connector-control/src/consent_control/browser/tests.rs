#![allow(clippy::unwrap_used)]

use trogon_nats::test_support::JetStreamTestServer;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;
use crate::authorization_attempts::callback_gateway::{BrowserBindingKey, BrowserCookie};

fn project(id: &str) -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId { value: id.to_owned() }.into(),
    }
}

fn connect(principal: &str) -> control::StartConnectRequest {
    control::StartConnectRequest {
        parent: project("project").into(),
        owner: types::ConnectionOwner {
            owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
                principal_id: types::PrincipalId {
                    value: principal.to_owned(),
                }
                .into(),
            }))),
        }
        .into(),
        target: control::ConnectTarget {
            method: Some(control::connect_target::Method::Oauth(Box::default())),
            ..Default::default()
        }
        .into(),
        mutation: control::ControlMutation {
            request_id: control::ControlRequestId {
                value: "request".to_owned(),
            }
            .into(),
            ..Default::default()
        }
        .into(),
    }
}

#[tokio::test]
async fn proof_is_bound_to_one_tenant_person_project_and_exact_request() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: BROWSER_PROOFS_BUCKET.to_owned(),
            max_age: constants::MAX_AGE,
            ..Default::default()
        })
        .await
        .unwrap();
    let registry = BrowserRegistry::new(bucket).unwrap();
    let initiators = InitiatorBindingKeys::new(1, [1; 32]).unwrap();
    let trust = BrowserConsentTrust::new(registry.clone(), initiators.clone(), NonZeroU32::new(2).unwrap());
    let context = ConsentContext {
        tenant: "tenant".to_owned(),
        principal: "alice".to_owned(),
    };
    let caller = AdminContext {
        namespace: AdminNamespace::Tenant(context.tenant.clone()),
        principal: context.principal.clone(),
    };
    let request = connect("alice");
    let operation = BrowserMutation::Connect(&request);
    let cookie_key = BrowserBindingKey::generate().unwrap();
    let digest = cookie_key.digest(BrowserCookie::generate().unwrap().value());
    assert!(matches!(
        trust.establish_request(&caller, &project("project"), operation).await,
        Err(ConsentTrustError::Denied)
    ));
    let key = registry.register(&context, operation, &digest).await.unwrap();
    assert_eq!(registry.register(&context, operation, &digest).await.unwrap(), key);
    let changed = cookie_key.digest(BrowserCookie::generate().unwrap().value());
    assert_eq!(
        registry.register(&context, operation, &changed).await,
        Err(ConsentTrustError::Denied)
    );
    assert_eq!(
        registry
            .register(&context, BrowserMutation::Connect(&connect("bob")), &digest)
            .await,
        Err(ConsentTrustError::Denied)
    );

    let trusted = trust
        .establish_request(&caller, &project("project"), operation)
        .await
        .unwrap();
    assert_eq!(trusted.browser.browser_binding_digest, digest);
    assert_eq!(trusted.browser.state_signing_version.value, 2);
    let session = CallbackSession {
        tenant_account_id: context.tenant,
        principal_id: context.principal,
    };
    assert_eq!(
        initiators.current_binding(&session, &key.attempt_id()),
        Some(trusted.browser.initiator_binding)
    );

    let mut other_request = request.clone();
    other_request.target = control::ConnectTarget {
        connector_release: types::ConnectorReleaseRef {
            release_id: types::ConnectorReleaseId {
                value: "another".to_owned(),
            }
            .into(),
            ..Default::default()
        }
        .into(),
        method: Some(control::connect_target::Method::Oauth(Box::default())),
    }
    .into();
    let other_person = AdminContext {
        principal: "bob".to_owned(),
        ..caller.clone()
    };
    let other_tenant = AdminContext {
        namespace: AdminNamespace::Tenant("other".to_owned()),
        ..caller.clone()
    };
    for (who, scope, request) in [
        (&caller, "project", &other_request),
        (&other_person, "project", &request),
        (&other_tenant, "project", &request),
        (&caller, "other", &request),
    ] {
        assert!(matches!(
            trust
                .establish_request(who, &project(scope), BrowserMutation::Connect(request))
                .await,
            Err(ConsentTrustError::Denied)
        ));
    }
}

#[tokio::test]
async fn proof_store_must_expire_entries() {
    let server = JetStreamTestServer::start().await;
    let bucket = server
        .jetstream()
        .await
        .create_key_value(kv::Config {
            bucket: BROWSER_PROOFS_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(matches!(BrowserRegistry::new(bucket), Err(ConsentTrustError::Denied)));
}
