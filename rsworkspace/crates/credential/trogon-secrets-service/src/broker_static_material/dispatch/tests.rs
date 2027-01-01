use std::sync::{Arc, Mutex, PoisonError};

use buffa::MessageField;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionId, ConnectionRef, CredentialOperationId, CredentialRoleName, Digest, PrincipalId,
    ProviderAppRef,
};
use trogonai_credential_broker_proto::custody::v1alpha1::CustodyOperationRef;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquiredAccessMetadata, AcquisitionEvidence, AcquisitionFailureReason, AcquisitionMethod, AcquisitionPurpose,
    AcquisitionRecipient, AcquisitionRef, SealedCredentialReply, StaticCredentialAcquisition, StaticCredentialKind,
    StoredOAuthGrant, acquisition_method, acquisition_purpose,
};

use super::*;
use crate::broker::ports::{CustodyMaterialOutcome, CustodyMaterialRequest};
use crate::broker_static_material::StaticMaterialError;

fn outcome() -> CustodyMaterialOutcome {
    CustodyMaterialOutcome {
        access_metadata: AcquiredAccessMetadata {
            credential_generation: 1,
            ..Default::default()
        },
        sealed_reply: SealedCredentialReply {
            xkey_sealed_reply: vec![1],
        },
    }
}

fn request(method: AcquisitionMethod) -> CustodyMaterialRequest {
    CustodyMaterialRequest {
        operation: CustodyOperationRef {
            acquisition_ref: MessageField::some(AcquisitionRef {
                tenant_id: MessageField::some(NodeId {
                    value: "tenant-node".to_owned(),
                }),
                resource_parent: MessageField::default(),
                acquisition_id: MessageField::default(),
            }),
            credential_operation_id: MessageField::some(CredentialOperationId {
                value: "custody-op".to_owned(),
            }),
        },
        acceptance: AcquisitionEvidence {
            connection_ref: MessageField::some(ConnectionRef {
                connection_id: MessageField::some(ConnectionId {
                    value: "connection-1".to_owned(),
                }),
                ..Default::default()
            }),
            credential_role: MessageField::some(CredentialRoleName {
                value: "api".to_owned(),
            }),
            method: MessageField::some(method),
            recipient: MessageField::some(AcquisitionRecipient {
                principal_id: MessageField::some(PrincipalId {
                    value: "runtime".to_owned(),
                }),
                registration_revision: 1,
                recovery_fence: 1,
                reply_key_sha256: vec![0; 32],
            }),
            request_digest: MessageField::some(Digest::default()),
            authorization_generation: 1,
            correlation_id: MessageField::some(AuditCorrelationId {
                value: "audit-1".to_owned(),
            }),
            purpose: MessageField::some(AcquisitionPurpose {
                purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
            }),
            ..Default::default()
        },
        credential_generation: 1,
        correlation_id: AuditCorrelationId {
            value: "audit-1".to_owned(),
        },
    }
}

fn static_method() -> AcquisitionMethod {
    AcquisitionMethod {
        method: Some(acquisition_method::Method::StaticCredential(Box::new(
            StaticCredentialAcquisition {
                kind: StaticCredentialKind::ApiKey.into(),
                binding_generation: 1,
            },
        ))),
    }
}

fn oauth_method() -> AcquisitionMethod {
    AcquisitionMethod {
        method: Some(acquisition_method::Method::StoredOauth(Box::new(StoredOAuthGrant {
            provider_app_ref: MessageField::some(ProviderAppRef::default()),
        }))),
    }
}

#[derive(Clone)]
struct FakeMaterial {
    calls: Arc<Mutex<usize>>,
    result: Result<CustodyMaterialOutcome, StaticMaterialError>,
    refusal: Option<AcquisitionFailureReason>,
}

impl FakeMaterial {
    fn new(result: Result<CustodyMaterialOutcome, StaticMaterialError>) -> Self {
        Self {
            calls: Arc::new(Mutex::new(0)),
            result,
            refusal: None,
        }
    }

    fn with_refusal(mut self, refusal: AcquisitionFailureReason) -> Self {
        self.refusal = Some(refusal);
        self
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl CustodyMaterial for FakeMaterial {
    type Error = StaticMaterialError;

    fn refusal(&self, _error: &Self::Error) -> Option<AcquisitionFailureReason> {
        self.refusal
    }

    async fn acquire(&self, _request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.result.clone()
    }
}

#[tokio::test]
async fn static_usage_never_falls_back_to_the_next_material() {
    let static_material = FakeMaterial::new(Ok(outcome()));
    let next = FakeMaterial::new(Ok(outcome()));
    let dispatch = BrokerStaticMaterial::new(static_material.clone(), next.clone());

    let result = dispatch.acquire(request(static_method())).await;
    assert!(result.is_ok());
    assert_eq!(static_material.calls(), 1);
    assert_eq!(next.calls(), 0);
}

#[tokio::test]
async fn non_static_usage_is_dispatched_only_to_the_next_material() {
    let static_material = FakeMaterial::new(Ok(outcome()));
    let next = FakeMaterial::new(Ok(outcome()));
    let dispatch = BrokerStaticMaterial::new(static_material.clone(), next.clone());

    let result = dispatch.acquire(request(oauth_method())).await;
    assert!(result.is_ok());
    assert_eq!(static_material.calls(), 0);
    assert_eq!(next.calls(), 1);
}

#[tokio::test]
async fn a_missing_method_fails_closed_without_touching_either_material() {
    let static_material = FakeMaterial::new(Ok(outcome()));
    let next = FakeMaterial::new(Ok(outcome()));
    let dispatch = BrokerStaticMaterial::new(static_material.clone(), next.clone());

    let error = dispatch
        .acquire(request(AcquisitionMethod { method: None }))
        .await
        .expect_err("missing method");
    assert!(matches!(&error, StaticDispatchError::MissingMethod));
    assert_eq!(dispatch.refusal(&error), Some(AcquisitionFailureReason::Denied));
    assert_eq!(static_material.calls(), 0);
    assert_eq!(next.calls(), 0);
}

#[tokio::test]
async fn static_refusals_keep_their_classification() {
    let static_material =
        FakeMaterial::new(Err(StaticMaterialError::StaleGeneration)).with_refusal(AcquisitionFailureReason::Denied);
    let next = FakeMaterial::new(Ok(outcome()));
    let dispatch = BrokerStaticMaterial::new(static_material, next);

    let error = dispatch.acquire(request(static_method())).await.expect_err("stale");
    assert!(matches!(
        &error,
        StaticDispatchError::Static(StaticMaterialError::StaleGeneration)
    ));
    assert_eq!(dispatch.refusal(&error), Some(AcquisitionFailureReason::Denied));
}

#[tokio::test]
async fn next_refusals_keep_their_classification() {
    let static_material = FakeMaterial::new(Ok(outcome()));
    let next = FakeMaterial::new(Err(StaticMaterialError::Unavailable))
        .with_refusal(AcquisitionFailureReason::CustodyUnavailable);
    let dispatch = BrokerStaticMaterial::new(static_material, next);

    let error = dispatch
        .acquire(request(oauth_method()))
        .await
        .expect_err("unavailable");
    assert!(matches!(
        &error,
        StaticDispatchError::Next(StaticMaterialError::Unavailable)
    ));
    assert_eq!(
        dispatch.refusal(&error),
        Some(AcquisitionFailureReason::CustodyUnavailable)
    );
}
