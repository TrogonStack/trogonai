#![allow(clippy::expect_used)]

use std::str::FromStr as _;

use async_nats::jetstream::{self, kv};
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_connector_control::admin::AdminStore as _;
use trogon_connector_control::admin_requests::{
    AdminMutationClaim, AdminMutationCreate, AdminMutationKey, AdminMutationPhase, AdminMutationStore as _,
    AdminMutationTarget, AdminMutationTargetKind,
};
use trogon_connector_control::catalog::PublishRelease;
use trogon_connector_control::runtime::{ConnectorRuntime, KvAdminRequests};
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;

fn publish_release() -> PublishRelease {
    let definition = catalog_v1::ConnectorDefinition {
        authentication_methods: vec![catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into()],
        credential_roles: vec![catalog_v1::CredentialRoleDefinition {
            role: types::CredentialRoleName {
                value: "access".to_owned(),
            }
            .into(),
            kind: catalog_v1::CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into(),
        }],
        egress_hosts: vec![
            trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost {
                host: "api.example.invalid".to_owned(),
                port: 443,
            },
        ],
        ..Default::default()
    };
    let bytes = definition.encode_to_vec();
    PublishRelease::try_from(catalog_v1::PublishConnectorRelease {
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        definition: definition.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(&bytes).to_vec(),
        }
        .into(),
        definition_bytes: bytes,
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "linear".to_owned(),
            }
            .into(),
        }
        .into(),
    })
    .expect("valid command")
}

fn claim() -> AdminMutationClaim {
    AdminMutationClaim {
        method: "PublishRelease".to_owned(),
        parent: "linear".to_owned(),
        target: AdminMutationTarget {
            kind: AdminMutationTargetKind::Release,
            parent: "linear".to_owned(),
            resource_id: "v1".to_owned(),
        },
        intent_digest: [3; 32],
        command_id: "00000000-0000-4000-8000-000000000001".to_owned(),
        phase: AdminMutationPhase::Claimed,
        response: None,
    }
}

#[tokio::test]
async fn jetstream_claim_cas_and_decider_command_recovery_are_durable() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "CONNECTOR_EVENTS".to_owned(),
            subjects: vec![
                "platform.connections.catalog.events.v1alpha1.>".to_owned(),
                "connections.provider_apps.events.v1alpha1.>".to_owned(),
                "connections.connections.events.v1alpha1.>".to_owned(),
            ],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "CONNECTOR_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    let projections = js
        .create_key_value(kv::Config {
            bucket: "CONNECTOR_PROJECTIONS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("projections");
    let request_bucket = js
        .create_key_value(kv::Config {
            bucket: "CONNECTOR_REQUESTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("requests");

    let runtime = ConnectorRuntime::new(
        js,
        events,
        snapshots,
        projections,
        "platform.connections.catalog.events.v1alpha1",
        "connections.provider_apps.events.v1alpha1",
        "connections.connections.events.v1alpha1",
    )
    .expect("protected runtime");
    let parent = types::ConnectorReleaseParent {
        connector_id: types::ConnectorId {
            value: "linear".to_owned(),
        }
        .into(),
    };
    let request_id = "00000000-0000-4000-8000-000000000010";
    let key = AdminMutationKey {
        owner: "platform".to_owned(),
        principal: "operator".to_owned(),
        method: "PublishRelease".to_owned(),
        parent: "linear".to_owned(),
        request_id: request_id.to_owned(),
    };
    let request_command_id = CommandId::from_str(request_id).expect("request command id");
    let command_id = CommandId::derive(&request_command_id.as_uuid(), key.storage_key().as_bytes());

    let revision = runtime
        .publish_release_with_command_id(&publish_release(), command_id)
        .await
        .expect("publish with stable command id");
    assert_eq!(
        runtime
            .recover_release_command(&parent, "v1", command_id)
            .await
            .expect("recover command"),
        Some(revision)
    );

    let requests = KvAdminRequests::new(request_bucket);
    let claimed = claim();
    assert_eq!(
        requests.create(&key, &claimed).await.expect("create claim"),
        AdminMutationCreate::Created(1)
    );
    assert_eq!(
        requests.create(&key, &claimed).await.expect("existing claim"),
        AdminMutationCreate::AlreadyExists
    );
    let loaded = requests.load(&key).await.expect("load claim").expect("claim");
    assert_eq!(loaded.claim, claimed);
    assert_eq!(loaded.revision, 1);

    let mut committed = claimed;
    committed.phase = AdminMutationPhase::Committed;
    committed.response = Some(vec![1, 2, 3]);
    assert!(!requests.compare_and_swap(&key, 2, &committed).await.expect("stale CAS"));
    assert!(
        requests
            .compare_and_swap(&key, 1, &committed)
            .await
            .expect("current CAS")
    );
    let loaded = requests.load(&key).await.expect("load committed").expect("claim");
    assert_eq!(loaded.claim, committed);
    assert_eq!(loaded.revision, 2);
}
