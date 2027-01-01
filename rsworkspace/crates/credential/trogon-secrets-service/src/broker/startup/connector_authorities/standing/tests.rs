use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_connection_audit::relay_journal::protected_relay_stream_config;
use trogon_connector_control::catalog::{BlockRelease, PublishRelease};
use trogon_connector_control::provider_account_claims::{
    ClaimTransition, HoldProviderAccount, claim_id_for_fingerprint,
};
use trogon_connector_control::provider_apps::{ReserveApp, UpdateApp};
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::account_claims::v1alpha1 as claims;
use trogonai_connections_proto::catalog::v1alpha1 as catalog;
use trogonai_connections_proto::provider_apps::v1alpha1 as apps;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use uuid::Uuid;

use super::*;
use crate::authorization_code_custody::ConnectorExchangeHistory;
use crate::broker_material::{RefreshAppSource, RefreshProfileError};

async fn bucket(js: &Context, name: &str) -> kv::Store {
    js.create_key_value(kv::Config {
        bucket: name.to_owned(),
        ..Default::default()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn native_connector_history_observes_a_blocked_release_without_reopening() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let mut events = protected_relay_stream_config("CONNECTOR_STANDING", "catalog").unwrap();
    events.subjects = vec!["catalog.>".to_owned(), "apps.>".to_owned(), "connections.>".to_owned()];
    let events = js.create_stream(events).await.unwrap();
    let snapshots = bucket(&js, "CONNECTOR_STANDING_SNAPSHOTS").await;
    let projections = bucket(&js, "CONNECTOR_STANDING_PROJECTIONS").await;

    let mut location = ConnectorHistoryLocation {
        events_stream: "CONNECTOR_STANDING".to_owned(),
        snapshots_bucket: snapshots.name.clone(),
        projections_bucket: projections.name.clone(),
        catalog_prefix: "catalog".to_owned(),
        app_prefix: "wrong-apps".to_owned(),
        connection_prefix: "connections".to_owned(),
    };
    assert!(matches!(
        location.open_runtime(&js).await,
        Err(ConnectorAuthoritiesError::ConnectorHistory(
            trogon_connector_control::runtime::RuntimeError::EventSubjectScope
        ))
    ));
    location.app_prefix = "apps".to_owned();
    let source = NativeConnectorHistory::open(&js, location).await.unwrap();

    let definition = catalog::ConnectorDefinition {
        authentication_methods: vec![catalog::AuthenticationMethod::OauthAuthorizationCode.into()],
        credential_roles: vec![catalog::CredentialRoleDefinition {
            role: Some(types::CredentialRoleName {
                value: "read".to_owned(),
            })
            .into(),
            kind: catalog::CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: catalog::AuthenticationMethod::OauthAuthorizationCode.into(),
        }],
        egress_hosts: vec![EgressHost {
            host: "api.example.invalid".to_owned(),
            port: 443,
        }],
        ..Default::default()
    };
    let definition_bytes = definition.encode_to_vec();
    let reference = ConnectorReleaseRef {
        resource_parent: Some(types::ConnectorReleaseParent {
            connector_id: Some(types::ConnectorId {
                value: "local-provider".to_owned(),
            })
            .into(),
        })
        .into(),
        release_id: Some(types::ConnectorReleaseId {
            value: "version-1".to_owned(),
        })
        .into(),
        definition_digest: Some(types::Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(&definition_bytes).to_vec(),
        })
        .into(),
    };
    let writer = ConnectorRuntime::new(js, events, snapshots, projections, "catalog", "apps", "connections").unwrap();
    let published = writer
        .publish_release(
            &PublishRelease::try_from(catalog::PublishConnectorRelease {
                resource_parent: reference.resource_parent.clone(),
                release_id: reference.release_id.clone(),
                definition: Some(definition).into(),
                definition_digest: reference.definition_digest.clone(),
                definition_bytes,
            })
            .expect("valid command"),
        )
        .await
        .unwrap();
    assert_eq!(
        source.release(&reference).await.unwrap().standing,
        catalog::ConnectorReleaseStanding::Published
    );
    let profile_history = source.history().unwrap();
    let (release, revision) = ConnectorExchangeHistory::release(profile_history, &reference)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        release.standing.as_known(),
        Some(catalog::ConnectorReleaseStanding::Published)
    );
    assert_eq!(revision, published);

    let mut mismatched = reference.clone();
    mismatched.definition_digest = Some(types::Digest {
        algorithm: "sha256".to_owned(),
        value: vec![0; 32],
    })
    .into();
    assert!(matches!(
        source.release(&mismatched).await,
        Err(AdmissionError::Denied("release digest"))
    ));

    writer
        .block_release(
            &BlockRelease::try_from(catalog::BlockConnectorRelease {
                resource_parent: reference.resource_parent.clone(),
                release_id: reference.release_id.clone(),
                reason: catalog::ConnectorReleaseBlockReason::Defect.into(),
            })
            .expect("valid command"),
            published,
        )
        .await
        .unwrap();
    assert_eq!(
        source.release(&reference).await.unwrap().standing,
        catalog::ConnectorReleaseStanding::Blocked
    );
    let (release, revision) = ConnectorExchangeHistory::release(profile_history, &reference)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        release.standing.as_known(),
        Some(catalog::ConnectorReleaseStanding::Blocked)
    );
    assert!(revision > published);

    verify_live_refresh_app(&source, &writer).await;
}

async fn verify_live_refresh_app(source: &NativeConnectorHistory, writer: &ConnectorRuntime) {
    let app_ref = ProviderAppRef {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: app_parent("app-project").into(),
    };
    let issuer = types::Issuer {
        value: "https://fixture.example.invalid".to_owned(),
    };
    let revision = writer
        .reserve_app(
            &ReserveApp::try_from(apps::ReserveProviderApp {
                provider_app_id: app_ref.provider_app_id.clone(),
                origin: apps::ProviderAppOrigin::CustomerSupplied.into(),
                connector_id: types::ConnectorId {
                    value: "local-provider".to_owned(),
                }
                .into(),
                issuer: issuer.clone().into(),
                resource_parent: app_ref.resource_parent.clone(),
            })
            .expect("valid command"),
        )
        .await
        .unwrap();
    let pending = RefreshAppSource::app(source, &app_ref).await.unwrap();
    assert_eq!(pending.lifecycle, apps::ProviderAppLifecycle::Pending);
    assert_eq!(pending.stream_revision, revision);
    assert_eq!(pending.issuer, issuer);
    assert!(pending.kind.is_none());

    let wrong_project = ProviderAppRef {
        resource_parent: app_parent("another-project").into(),
        ..app_ref.clone()
    };
    assert!(matches!(
        RefreshAppSource::app(source, &wrong_project).await,
        Err(RefreshProfileError::Denied)
    ));

    let kind = apps::ProviderAppKind {
        kind: Some(apps::provider_app_kind::Kind::OauthClient(Box::new(
            apps::OAuthClientApp {
                client_id: "local-client".to_owned(),
                client_authentication_method: types::ClientAuthenticationMethod::None.into(),
                issuer: issuer.into(),
                ..Default::default()
            },
        ))),
    };
    let revision = writer
        .update_app(
            &UpdateApp::try_from(apps::ActivateProviderApp {
                provider_app_id: app_ref.provider_app_id.clone(),
                resource_parent: app_ref.resource_parent.clone(),
                kind: kind.clone().into(),
                discovery: Default::default(),
            })
            .expect("valid command"),
            revision,
        )
        .await
        .unwrap();
    let active = RefreshAppSource::app(source, &app_ref).await.unwrap();
    assert_eq!(active.lifecycle, apps::ProviderAppLifecycle::Active);
    assert_eq!(active.stream_revision, revision);
    assert_eq!(active.kind, Some(kind));
}

fn app_parent(project: &str) -> types::ProviderAppParent {
    types::ProviderAppParent {
        scope: Some(types::provider_app_parent::Scope::Project(Box::new(
            types::ProjectResourceParent {
                project_id: ProjectId {
                    value: project.to_owned(),
                }
                .into(),
            },
        ))),
    }
}

#[tokio::test]
async fn native_account_claims_read_the_connection_project_and_observe_release() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let prefix = "account-claims";
    let events = js
        .create_stream(protected_relay_stream_config("ACCOUNT_CLAIMS", prefix).unwrap())
        .await
        .unwrap();
    let snapshots = bucket(&js, "ACCOUNT_CLAIMS_SNAPSHOTS").await;
    let mut location = HistoryLocation {
        events_stream: "ACCOUNT_CLAIMS".to_owned(),
        snapshots_bucket: snapshots.name.clone(),
        subject_prefix: "other-claims".to_owned(),
    };
    assert!(matches!(
        NativeAccountClaims::open(
            &js,
            HistoryLocation {
                events_stream: location.events_stream.clone(),
                snapshots_bucket: location.snapshots_bucket.clone(),
                subject_prefix: location.subject_prefix.clone(),
            },
        )
        .await,
        Err(ConnectorAuthoritiesError::AccountClaimSubjects)
    ));
    location.subject_prefix = prefix.to_owned();
    let source = NativeAccountClaims::open(&js, location).await.unwrap();

    let project = |value: &str| types::ProjectResourceParent {
        project_id: Some(ProjectId {
            value: value.to_owned(),
        })
        .into(),
    };
    let parent = project("custody-project");
    let fingerprint = types::ProviderAccountFingerprint {
        value: vec![7; 32],
        generation: 1,
    };
    let claim_id = claim_id_for_fingerprint(&fingerprint).unwrap();
    let connection_id = types::ConnectionId {
        value: "connection-1".to_owned(),
    };
    let command_id = || CommandId::new(Uuid::now_v7());
    let writer = ProviderAccountClaimStore::new(js, events, snapshots, prefix, &parent).unwrap();
    let held = writer
        .hold(
            command_id(),
            &HoldProviderAccount::try_from(claims::HoldProviderAccount {
                claim_id: Some(claim_id.clone()).into(),
                fingerprint: Some(fingerprint.clone()).into(),
                connection_id: Some(connection_id.clone()).into(),
                attempt_id: Some(types::AuthorizationAttemptId {
                    value: "attempt-1".to_owned(),
                })
                .into(),
                resource_parent: Some(parent.clone()).into(),
            })
            .expect("valid command"),
        )
        .await
        .unwrap();
    let bound = writer
        .transition(
            command_id(),
            &ClaimTransition::try_from(claims::BindProviderAccount {
                claim_id: Some(claim_id.clone()).into(),
                connection_id: Some(connection_id.clone()).into(),
                resource_parent: Some(parent.clone()).into(),
            })
            .expect("valid command"),
            held,
        )
        .await
        .unwrap();
    let query = AccountClaimQuery {
        tenant_id: NodeId {
            value: "tenant-1".to_owned(),
        },
        connection_ref: ConnectionRef {
            connection_id: Some(connection_id.clone()).into(),
            resource_parent: Some(parent.clone()).into(),
            ..Default::default()
        },
        claim_id: claim_id.clone(),
        provider_account: types::ProviderAccount {
            fingerprint: Some(fingerprint.clone()).into(),
            ..Default::default()
        },
    };
    let live = source.claim(query.clone()).await.unwrap();
    assert_eq!(live.fingerprint, fingerprint);
    assert_eq!(live.holder, Some(connection_id.clone()));
    assert_eq!(live.lifecycle, claims::ProviderAccountClaimLifecycle::Bound);

    let mut wrong_project = query.clone();
    wrong_project.connection_ref.resource_parent = Some(project("execution-project")).into();
    assert!(matches!(
        source.claim(wrong_project).await,
        Err(AdmissionError::Denied("account claim"))
    ));

    writer
        .transition(
            command_id(),
            &ClaimTransition::try_from(claims::ReleaseProviderAccount {
                claim_id: Some(claim_id).into(),
                connection_id: Some(connection_id).into(),
                resource_parent: Some(parent).into(),
                reason: claims::ProviderAccountReleaseReason::HolderRevoked.into(),
            })
            .expect("valid command"),
            bound,
        )
        .await
        .unwrap();
    assert_eq!(
        source.claim(query).await.unwrap().lifecycle,
        claims::ProviderAccountClaimLifecycle::Released,
    );
}
