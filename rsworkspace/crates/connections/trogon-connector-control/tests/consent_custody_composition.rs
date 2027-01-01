#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use async_nats::jetstream::{self, kv, stream};
use buffa::Message as _;
use futures::StreamExt as _;
use trogon_connector_control::authorization_attempts::{
    AttemptStore, BrowserProof, ConsentAction, ConsentAuthorizer, ConsentContext, ConsentError, ConsentRedirect,
    ConsentService, ResolvedStartConnect,
};
use trogon_connector_control::consent_custody::NatsConsentCustody;
use trogon_connector_control::consent_runtime::{ConsentRuntime, ConsentRuntimeConfig};
use trogon_connector_control::runtime::ConnectorRuntime;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1 as state_v1;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;
use trogonai_secrets_exchange_proto::v1alpha1::open_transaction_capsule_response::Result as OpenResult;

const TENANT: &str = "tenant";
const RUNTIME_SERVICE: &str = "connections";
const CAPSULE_SUBJECT: &str = "tenant.secrets.v1.service.connections.SecretExchangeService.OpenTransactionCapsule";
const ATTEMPT_PREFIX: &str = "connections.authorization_attempts.events.v1alpha1";
const CONNECTION_PREFIX: &str = "connections.connections.events.v1alpha1";

fn parent(project: &str) -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: project.to_owned(),
        }
        .into(),
    }
}

fn release() -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: vec![3; 32],
        }
        .into(),
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "connector".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn app() -> types::ProviderAppRef {
    types::ProviderAppRef {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent("project")))),
        }
        .into(),
    }
}

fn owner() -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: parent("project").project_id,
        }))),
    }
}

fn callback() -> attempts_v1::CallbackBinding {
    attempts_v1::CallbackBinding {
        state_nonce_id: attempts_v1::StateNonceId {
            value: "nonce".to_owned(),
        }
        .into(),
        state_signing_version: attempts_v1::StateSigningKeyVersion { value: 1 }.into(),
        browser_binding_digest: attempts_v1::BrowserBindingDigest { value: vec![7; 32] }.into(),
        initiator_binding: attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![8; 32],
        }
        .into(),
    }
}

fn resolved() -> ResolvedStartConnect {
    ResolvedStartConnect {
        owner: owner(),
        release: release(),
        app: app(),
        authority: attempts_v1::RequestedAuthority {
            required_scopes: vec![types::ProviderScope {
                value: "read".to_owned(),
            }],
            optional_scopes: vec![types::ProviderScope {
                value: "write".to_owned(),
            }],
        },
        redirect_uri: attempts_v1::RedirectUri {
            value: "https://console.example.invalid/oauth/callback".to_owned(),
        },
        expected_issuer: types::Issuer {
            value: "https://issuer.example.invalid".to_owned(),
        },
        response_issuer_required: false,
        discovery: None,
        resource: None,
        own_grant: None,
        browser: BrowserProof {
            state_nonce_id: callback().state_nonce_id.into_option().expect("nonce"),
            state_signing_version: callback().state_signing_version.into_option().expect("version"),
            browser_binding_digest: callback().browser_binding_digest.into_option().expect("digest"),
            initiator_binding: callback().initiator_binding.into_option().expect("initiator"),
        },
    }
}

fn control_request(request_id: &str) -> control_v1::StartConnectRequest {
    control_v1::StartConnectRequest {
        parent: parent("project").into(),
        mutation: control_v1::ControlMutation {
            request_id: control_v1::ControlRequestId {
                value: request_id.to_owned(),
            }
            .into(),
            issued_at: buffa_types::google::protobuf::Timestamp {
                seconds: 1_000,
                nanos: 0,
                ..Default::default()
            }
            .into(),
            expected_revision: None,
        }
        .into(),
        owner: owner().into(),
        target: control_v1::ConnectTarget {
            connector_release: release().into(),
            method: Some(control_v1::connect_target::Method::Oauth(Box::new(
                control_v1::OAuthConnectOptions {
                    optional_scopes: vec![types::ProviderScope {
                        value: "write".to_owned(),
                    }],
                },
            ))),
        }
        .into(),
    }
}

async fn connector_runtime(js: &jetstream::Context) -> ConnectorRuntime {
    let events = js
        .create_stream(stream::Config {
            name: "CONNECTOR_EVENTS".to_owned(),
            subjects: vec![
                "platform.connections.catalog.events.v1alpha1.>".to_owned(),
                "connections.provider_apps.events.v1alpha1.>".to_owned(),
                format!("{CONNECTION_PREFIX}.>"),
            ],
            storage: stream::StorageType::File,
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("connector events");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "CONNECTOR_SNAPSHOTS".to_owned(),
            history: 1,
            ..Default::default()
        })
        .await
        .expect("connector snapshots");
    let projections = js
        .create_key_value(kv::Config {
            bucket: "CONNECTOR_PROJECTIONS".to_owned(),
            history: 1,
            ..Default::default()
        })
        .await
        .expect("connector projections");
    ConnectorRuntime::new(
        js.clone(),
        events,
        snapshots,
        projections,
        "platform.connections.catalog.events.v1alpha1",
        "connections.provider_apps.events.v1alpha1",
        CONNECTION_PREFIX,
    )
    .expect("connector runtime")
}

fn consent_config() -> ConsentRuntimeConfig {
    ConsentRuntimeConfig::new(
        ATTEMPT_PREFIX,
        "AUTHORIZATION_ATTEMPTS",
        "AUTHORIZATION_ATTEMPT_SNAPSHOTS",
        "CONSENT_MUTATION_CLAIMS",
    )
}

struct AllowAll;

impl ConsentAuthorizer for AllowAll {
    fn authorize(
        &self,
        _context: &ConsentContext,
        _action: ConsentAction,
        _parent: &types::ProjectResourceParent,
        _owner: Option<&types::ConnectionOwner>,
    ) -> Result<(), ConsentError> {
        Ok(())
    }
}

struct ChallengeRedirect;

impl ConsentRedirect for ChallengeRedirect {
    type Error = ConsentError;

    async fn redirect(
        &self,
        attempt: &state_v1::AuthorizationAttempt,
        capsule: &exchange_v1::TransactionCapsule,
    ) -> Result<control_v1::BrowserAuthorizationRedirect, Self::Error> {
        Ok(control_v1::BrowserAuthorizationRedirect {
            authorization_url: format!(
                "https://issuer.example.invalid/authorize?code_challenge={}&code_challenge_method={}",
                capsule.code_challenge, capsule.code_challenge_method
            ),
            expires_at: attempt.expires_at.clone(),
        })
    }
}

async fn serve_capsule_once(
    client: async_nats::Client,
    capsule: exchange_v1::TransactionCapsule,
) -> tokio::task::JoinHandle<exchange_v1::OpenTransactionCapsuleRequest> {
    let mut subscription = client.subscribe(CAPSULE_SUBJECT).await.expect("subscribe");
    tokio::spawn(async move {
        let message = subscription.next().await.expect("capsule request");
        let request = exchange_v1::OpenTransactionCapsuleRequest::decode_from_slice(&message.payload)
            .expect("decode capsule request");
        let reply = exchange_v1::OpenTransactionCapsuleResponse {
            result: Some(OpenResult::from(capsule)),
        };
        client
            .publish(message.reply.expect("reply subject"), reply.encode_to_vec().into())
            .await
            .expect("publish capsule");
        request
    })
}

#[tokio::test]
async fn composes_with_consent_runtime_and_records_the_custody_capsule() {
    check_capsule(owner()).await;
}

#[tokio::test]
async fn personal_consent_records_the_owner_in_the_connection_and_attempt() {
    check_capsule(types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId { value: "person".into() }.into(),
        }))),
    })
    .await;
}

async fn check_capsule(expected: types::ConnectionOwner) {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let client = server.client().await;
    let connections = connector_runtime(&js).await;
    let (runtime, mutations) = ConsentRuntime::provision(js.clone(), connections, parent("project"), consent_config())
        .await
        .expect("consent runtime");
    let capsule = exchange_v1::TransactionCapsule {
        capsule_ref: SecretRef { id: "a".repeat(43) }.into(),
        code_challenge: "c".repeat(43),
        code_challenge_method: "S256".to_owned(),
    };
    let served = serve_capsule_once(client.clone(), capsule.clone()).await;
    let custody = NatsConsentCustody::new(client, TENANT, RUNTIME_SERVICE).expect("custody");
    let service =
        ConsentService::new(runtime.clone(), custody, mutations, AllowAll, ChallengeRedirect).with_clock(|| 1_000);
    let context = ConsentContext {
        tenant: TENANT.to_owned(),
        principal: "person".to_owned(),
    };

    let mut request = control_request(&uuid::Uuid::new_v4().to_string());
    request.owner = expected.clone().into();
    let mut selection = resolved();
    selection.owner = expected.clone();
    let started = service
        .start_connect(&context, request, selection)
        .await
        .expect("start connect");

    assert!(!started.replay);
    let redirect = started.consent.redirect.as_option().expect("redirect");
    assert!(redirect.authorization_url.contains(&"c".repeat(43)));
    let status = started.consent.status.as_option().expect("status");
    let attempt_id = status
        .resource
        .as_option()
        .and_then(|resource| resource.attempt_id.as_option())
        .map(|id| id.value.clone())
        .expect("attempt id");
    let (attempt, _) = runtime
        .load_attempt(&parent("project"), &attempt_id)
        .await
        .expect("load attempt");
    let attempt = attempt.present().expect("attempt");
    assert_eq!(attempt.target.owner.as_option(), Some(&expected));
    let (state, _) = runtime
        .connections()
        .load_connection(&parent("project"), &status.connection.connection_id.value)
        .await
        .expect("reservation");
    assert_eq!(
        state.present().expect("pending connection").owner.as_option(),
        Some(&expected)
    );
    assert_eq!(attempt.capsule_ref.as_option(), Some(&SecretRef { id: "a".repeat(43) }));
    let opened = served.await.expect("served request");
    assert_eq!(
        opened
            .attempt_ref
            .as_option()
            .and_then(|reference| reference.attempt_id.as_option())
            .map(|id| id.value.as_str()),
        Some(attempt_id.as_str())
    );
}
