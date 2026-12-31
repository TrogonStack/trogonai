use custody_operation_receipt::Settlement;
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use buffa::MessageField;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, CredentialOperationId, ProjectResourceParent,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{CustodyOperationRef, custody_operation_receipt};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquiredAccessMetadata, AcquisitionEvidence, AcquisitionId, AcquisitionRef, SealedCredentialReply,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;
use crate::broker::ports::{
    CustodyAdmission, CustodyAdmissionGrant, CustodyMaterial, CustodyMaterialOutcome, CustodyMaterialRequest,
};
use crate::broker::store::{BrokerStoreConfig, BrokerStores};

fn operation() -> CustodyOperationRef {
    operation_with_id(2)
}

fn operation_with_id(id: u8) -> CustodyOperationRef {
    CustodyOperationRef {
        acquisition_ref: MessageField::some(AcquisitionRef {
            tenant_id: MessageField::some(NodeId {
                value: "node-tenant".to_owned(),
            }),
            resource_parent: MessageField::some(ProjectResourceParent {
                project_id: MessageField::some(ProjectId {
                    value: "execution".to_owned(),
                }),
            }),
            acquisition_id: MessageField::some(AcquisitionId { sha256: vec![id; 32] }),
        }),
        credential_operation_id: MessageField::some(CredentialOperationId {
            value: "custody-1".to_owned(),
        }),
    }
}

struct FakeAdmission;

impl CustodyAdmission for FakeAdmission {
    type Error = Infallible;

    async fn authorize(&self, _context: &CustodyCallContext) -> Result<CustodyAdmissionGrant, Self::Error> {
        Ok(CustodyAdmissionGrant {
            acceptance: AcquisitionEvidence::default(),
            credential_generation: 1,
        })
    }
}

#[derive(Clone)]
struct FakeMaterial {
    calls: Arc<AtomicUsize>,
    metadata: AcquiredAccessMetadata,
    credential: SealedCredentialReply,
}

impl CustodyMaterial for FakeMaterial {
    type Error = Infallible;

    async fn acquire(&self, _request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(CustodyMaterialOutcome {
            access_metadata: self.metadata.clone(),
            sealed_reply: self.credential.clone(),
        })
    }
}

struct FakeKeyPolicy;

impl KeyPolicy for FakeKeyPolicy {
    type Error = Infallible;

    async fn recheck(&self, _request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        Ok(KeyPolicyDecision::Eligible)
    }
}

struct DenyRefreshedGeneration;

impl KeyPolicy for DenyRefreshedGeneration {
    type Error = Infallible;

    async fn recheck(&self, request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        Ok(if request.credential_generation == 1 {
            KeyPolicyDecision::Eligible
        } else {
            KeyPolicyDecision::Denied
        })
    }
}

struct FailingMaterial(Option<AcquisitionFailureReason>);

impl CustodyMaterial for FailingMaterial {
    type Error = std::io::Error;

    async fn acquire(&self, _request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        Err(std::io::Error::other("fixture material failure"))
    }

    fn refusal(&self, _error: &Self::Error) -> Option<AcquisitionFailureReason> {
        self.0
    }
}

#[tokio::test]
async fn material_refusals_and_uncertain_effects_have_distinct_durable_receipts() {
    let server = JetStreamTestServer::start().await;
    let stores = BrokerStores::open(server.jetstream().await, BrokerStoreConfig::default())
        .await
        .expect("open stores");

    for (id, reason) in [(2, Some(AcquisitionFailureReason::KeyDenied)), (3, None)] {
        let runtime = CustodyRuntime::new(
            stores.custody.clone(),
            FakeAdmission,
            FailingMaterial(reason),
            FakeKeyPolicy,
        );
        let operation = operation_with_id(id);
        let context = CustodyCallContext {
            operation: operation.clone(),
            correlation_id: AuditCorrelationId {
                value: "audit-1".to_owned(),
            },
        };
        assert!(matches!(
            runtime.dispatch(context).await.expect("dispatch"),
            CustodyDispatchOutcome::Receipt(_)
        ));
        let CustodyReceiptOutcome::Receipt(receipt) = runtime.receipt(&operation).await.expect("receipt") else {
            panic!("expected receipt");
        };
        match (reason, receipt.settlement) {
            (Some(expected), Some(Settlement::Failed(failure))) => {
                assert_eq!(failure.reason.as_known(), Some(expected))
            }
            (None, Some(Settlement::OutcomeUnknown(_))) => {}
            _ => panic!("unexpected settlement"),
        }
    }
}

#[derive(Clone)]
struct DenyAfterFirstCheck {
    calls: Arc<AtomicUsize>,
}

impl KeyPolicy for DenyAfterFirstCheck {
    type Error = Infallible;

    async fn recheck(&self, _request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        let check = self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(if check == 0 {
            KeyPolicyDecision::Eligible
        } else {
            KeyPolicyDecision::Denied
        })
    }
}

#[tokio::test]
async fn dispatch_claims_once_and_returns_a_sealed_result() {
    let server = JetStreamTestServer::start().await;
    let stores = BrokerStores::open(server.jetstream().await, BrokerStoreConfig::default())
        .await
        .expect("open stores");
    let calls = Arc::new(AtomicUsize::new(0));
    let runtime = CustodyRuntime::new(
        stores.custody,
        FakeAdmission,
        FakeMaterial {
            calls: Arc::clone(&calls),
            metadata: AcquiredAccessMetadata {
                credential_generation: 1,
                ..Default::default()
            },
            credential: SealedCredentialReply {
                xkey_sealed_reply: vec![5; 32],
            },
        },
        FakeKeyPolicy,
    );
    let context = CustodyCallContext {
        operation: operation(),
        correlation_id: AuditCorrelationId {
            value: "audit-1".to_owned(),
        },
    };

    let first = runtime.dispatch(context.clone()).await.expect("dispatch");
    assert!(matches!(first, CustodyDispatchOutcome::Acquired(_)));
    let second = runtime.dispatch(context).await.expect("duplicate");
    assert!(matches!(second, CustodyDispatchOutcome::Receipt(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "duplicate never re-reads material");

    let receipt = runtime.receipt(&operation()).await.expect("receipt");
    let CustodyReceiptOutcome::Receipt(receipt) = receipt else {
        panic!("expected receipt");
    };
    assert!(matches!(
        receipt.settlement,
        Some(custody_operation_receipt::Settlement::Succeeded(_))
    ));
}

#[tokio::test]
async fn receipt_for_an_unclaimed_operation_is_unobserved() {
    let server = JetStreamTestServer::start().await;
    let stores = BrokerStores::open(server.jetstream().await, BrokerStoreConfig::default())
        .await
        .expect("open stores");
    let runtime = CustodyRuntime::new(
        stores.custody,
        FakeAdmission,
        FakeMaterial {
            calls: Arc::new(AtomicUsize::new(0)),
            metadata: AcquiredAccessMetadata::default(),
            credential: SealedCredentialReply::default(),
        },
        FakeKeyPolicy,
    );
    assert!(matches!(
        runtime.receipt(&operation()).await.expect("receipt"),
        CustodyReceiptOutcome::Unobserved
    ));
}

#[tokio::test]
async fn key_denial_after_material_keeps_custody_success_without_material() {
    let server = JetStreamTestServer::start().await;
    let stores = BrokerStores::open(server.jetstream().await, BrokerStoreConfig::default())
        .await
        .expect("open stores");
    let runtime = CustodyRuntime::new(
        stores.custody,
        FakeAdmission,
        FakeMaterial {
            calls: Arc::new(AtomicUsize::new(0)),
            metadata: AcquiredAccessMetadata {
                credential_generation: 1,
                ..Default::default()
            },
            credential: SealedCredentialReply {
                xkey_sealed_reply: vec![5; 32],
            },
        },
        DenyAfterFirstCheck {
            calls: Arc::new(AtomicUsize::new(0)),
        },
    );
    let context = CustodyCallContext {
        operation: operation(),
        correlation_id: AuditCorrelationId {
            value: "audit-1".to_owned(),
        },
    };
    let outcome = runtime.dispatch(context).await.expect("dispatch");
    assert!(matches!(outcome, CustodyDispatchOutcome::Receipt(_)));
    let CustodyReceiptOutcome::Receipt(receipt) = runtime.receipt(&operation()).await.expect("receipt") else {
        panic!("expected receipt");
    };
    assert!(matches!(
        receipt.settlement,
        Some(custody_operation_receipt::Settlement::Succeeded(_))
    ));
}

#[tokio::test]
async fn post_material_key_check_uses_the_refreshed_generation() {
    let server = JetStreamTestServer::start().await;
    let stores = BrokerStores::open(server.jetstream().await, BrokerStoreConfig::default())
        .await
        .expect("open stores");
    let calls = Arc::new(AtomicUsize::new(0));
    let runtime = CustodyRuntime::new(
        stores.custody,
        FakeAdmission,
        FakeMaterial {
            calls: Arc::clone(&calls),
            metadata: AcquiredAccessMetadata {
                credential_generation: 2,
                ..Default::default()
            },
            credential: SealedCredentialReply {
                xkey_sealed_reply: vec![5; 32],
            },
        },
        DenyRefreshedGeneration,
    );
    let outcome = runtime
        .dispatch(CustodyCallContext {
            operation: operation(),
            correlation_id: AuditCorrelationId {
                value: "audit-1".to_owned(),
            },
        })
        .await
        .expect("dispatch");

    let CustodyDispatchOutcome::Receipt(receipt) = outcome else {
        panic!("expected metadata-only receipt");
    };
    let Some(custody_operation_receipt::Settlement::Succeeded(metadata)) = receipt.settlement else {
        panic!("expected custody success");
    };
    assert_eq!(metadata.credential_generation, 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
