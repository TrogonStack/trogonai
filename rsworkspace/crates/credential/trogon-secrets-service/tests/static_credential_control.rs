#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use async_nats::RequestErrorKind;
use buffa::{Message as _, MessageField};
use buffa_types::google::protobuf::Timestamp;
use grpc_nats_micro::ContentType;
use grpc_nats_micro::status_codec::decode_reply;
use nkeys::KeyPair;
use tokio_util::sync::CancellationToken;
use trogon_nats::test_support::CoreTestServer;
use trogon_secrets_service::AdmissionLimit;
use trogon_secrets_service::static_credential_control::{
    CommitmentInput, MAX_REQUEST_BYTES, MAX_SEALED_SUBMISSION_BYTES, PrivateMaterialCommitment,
    PrivateMaterialCommitmentKey, StaticControlError, StaticControlHandler, StaticControlWire,
    StaticCredentialControlServer, StaticManagementCaller, StaticMaterial,
};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionResourceName;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionId, ConnectorId, ConnectorReleaseId, ConnectorReleaseParent, ConnectorReleaseRef, Digest, PrincipalId,
    ProjectResourceParent,
};
use trogonai_connections_proto::control::v1alpha1::{
    ControlAction, ControlMutation, ControlRequestId, ControlRequestPhase, ControlRequestRecord,
};
use trogonai_credential_broker_proto::material::v1alpha1::{
    ProvisionStaticConnectionIntent, ProvisionStaticConnectionRequest, ProvisionStaticConnectionResponse,
    ReplaceStaticCredentialRequest, ReplaceStaticCredentialResponse, StaticCandidateReservation,
    StaticCredentialSubmission, static_candidate_reservation, static_credential_submission,
};
use trogonai_credential_broker_proto::v1alpha1::StaticCredentialKind;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

#[test]
fn private_commitment_covers_typed_intent_and_exact_material() {
    let key = PrivateMaterialCommitmentKey::new(3, [7u8; 32]).expect("key");
    let material = StaticMaterial::api_key(b"first".to_vec()).expect("material");
    let reservation = StaticCandidateReservation {
        tenant_id: MessageField::some(NodeId {
            value: "tenant".to_owned(),
        }),
        operator_id: MessageField::some(PrincipalId {
            value: "operator".to_owned(),
        }),
        action: Some(static_candidate_reservation::Action::Provision(Box::default())),
        ..Default::default()
    };
    let input = CommitmentInput {
        reservation: &reservation,
        material: &material,
    };
    let first = PrivateMaterialCommitment::new(&key, &input);
    assert!(first.verify(&key, &input));

    let changed = StaticMaterial::api_key(b"second".to_vec()).expect("material");
    let changed = CommitmentInput {
        material: &changed,
        ..input
    };
    assert!(!first.verify(&key, &changed));
}

#[test]
fn protected_wire_decodes_one_typed_submission() {
    let wire = StaticControlWire::new().expect("wire");
    let submission = StaticCredentialSubmission {
        tenant_id: MessageField::some(NodeId {
            value: "tenant".to_owned(),
        }),
        operator_id: MessageField::some(PrincipalId {
            value: "operator".to_owned(),
        }),
        action: Some(static_credential_submission::Action::Provision(Box::new(
            provision_intent(),
        ))),
        material: Some(static_credential_submission::Material::ApiKey(b"key".to_vec())),
    };
    let decoded = wire.decode_submission(&submission.encode_to_vec()).expect("submission");
    assert_eq!(decoded, submission);
}

#[test]
fn the_outer_ciphertext_bound_is_96_kib() {
    assert_eq!(MAX_SEALED_SUBMISSION_BYTES, 96 * 1024);
    const { assert!(MAX_REQUEST_BYTES > MAX_SEALED_SUBMISSION_BYTES) };
    assert!(StaticMaterial::api_key(vec![0; MAX_SEALED_SUBMISSION_BYTES + 1]).is_err());
}

struct TestHandler;

impl StaticControlHandler for TestHandler {
    async fn provision(
        &self,
        _caller: StaticManagementCaller,
        request: ProvisionStaticConnectionRequest,
    ) -> Result<ProvisionStaticConnectionResponse, StaticControlError> {
        let intent = request.intent.as_option().expect("intent");
        let mutation = intent.mutation.as_option().expect("mutation");
        let parent = intent.parent.as_option().expect("parent");
        Ok(ProvisionStaticConnectionResponse {
            receipt: MessageField::some(ControlRequestRecord {
                request_id: mutation.request_id.clone(),
                action: ControlAction::ProvisionStaticConnection.into(),
                phase: ControlRequestPhase::Committed.into(),
                connection: MessageField::some(ConnectionResourceName {
                    resource_parent: MessageField::some(parent.clone()),
                    connection_id: MessageField::some(ConnectionId {
                        value: "connection".to_owned(),
                    }),
                }),
                accepted_at: MessageField::some(Timestamp {
                    seconds: 1,
                    nanos: 0,
                    ..Default::default()
                }),
                resource_parent: MessageField::some(parent.clone()),
                ..Default::default()
            }),
        })
    }

    async fn replace(
        &self,
        _caller: StaticManagementCaller,
        _request: ReplaceStaticCredentialRequest,
    ) -> Result<ReplaceStaticCredentialResponse, StaticControlError> {
        Err(StaticControlError::Denied)
    }
}

#[tokio::test]
async fn the_typed_nats_server_admits_the_protected_route_and_enforces_the_wire_bound() {
    let server = CoreTestServer::start().await;
    let tenant = KeyPair::new_account().public_key();
    let inbox_prefix = format!("_INBOX.{tenant}.service.management-edge");
    let client = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(&inbox_prefix)
        .connect(server.address())
        .await
        .expect("client");
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(
        StaticCredentialControlServer::bind(client.clone(), TestHandler, AdmissionLimit::default())
            .await
            .expect("bind")
            .run(shutdown.clone()),
    );

    let subject =
        format!("{tenant}.secrets.v1.service.management-edge.StaticCredentialControlService.ProvisionStaticConnection");
    let request = ProvisionStaticConnectionRequest {
        intent: MessageField::some(provision_intent()),
        xkey_sealed_submission: vec![1, 2, 3],
    };
    let payload = request.encode_to_vec();
    let response = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match client.request(subject.clone(), payload.clone().into()).await {
                Ok(response) => break response,
                Err(error) if error.kind() == RequestErrorKind::NoResponders => {
                    tokio::task::yield_now().await;
                }
                Err(error) => panic!("request failed: {error}"),
            }
        }
    })
    .await
    .expect("response");
    let decoded = decode_reply::<ProvisionStaticConnectionResponse>(
        response.headers.as_ref(),
        &response.payload,
        ContentType::Protobuf,
    )
    .expect("typed response");
    assert_eq!(
        decoded.receipt.as_option().map(|receipt| receipt.action.as_known()),
        Some(Some(ControlAction::ProvisionStaticConnection))
    );

    let too_large = client
        .request(subject, vec![0u8; MAX_REQUEST_BYTES + 1].into())
        .await
        .expect("response");
    assert!(
        decode_reply::<ProvisionStaticConnectionResponse>(
            too_large.headers.as_ref(),
            &too_large.payload,
            ContentType::Protobuf,
        )
        .is_err()
    );

    shutdown.cancel();
    running.await.expect("server task").expect("server");
}

fn provision_intent() -> ProvisionStaticConnectionIntent {
    ProvisionStaticConnectionIntent {
        parent: MessageField::some(ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: "project".to_owned(),
            }),
        }),
        mutation: MessageField::some(ControlMutation {
            request_id: MessageField::some(ControlRequestId {
                value: "00000000-0000-4000-8000-000000000001".to_owned(),
            }),
            issued_at: MessageField::some(Timestamp {
                seconds: 1,
                nanos: 0,
                ..Default::default()
            }),
            expected_revision: None,
        }),
        connector_release: MessageField::some(ConnectorReleaseRef {
            release_id: MessageField::some(ConnectorReleaseId {
                value: "release".to_owned(),
            }),
            definition_digest: MessageField::some(Digest {
                algorithm: "sha256".to_owned(),
                value: vec![0; 32],
            }),
            resource_parent: MessageField::some(ConnectorReleaseParent {
                connector_id: MessageField::some(ConnectorId {
                    value: "connector".to_owned(),
                }),
            }),
        }),
        kind: StaticCredentialKind::ApiKey.into(),
    }
}
