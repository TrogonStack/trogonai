use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use std::time::Instant;
use tokio::sync::oneshot;

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, CredentialOperationId, InvocationId, PrincipalId,
    ProjectResourceParent, ProxyBindingId, ProxyBindingRef,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{
    CustodyOperationReceipt, CustodyOperationRef, CustodyRequestFailure, LiveCustodyResult, custody_operation_receipt,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquiredAccessMetadata, AcquisitionEvidence, AcquisitionFailureReason,
    AcquisitionPurpose, AcquisitionRecipient, AcquisitionStatus, ConnectorCredentialUse,
    GetCredentialAcquisitionRequest, ReplyWithholdingReason, SealedCredentialReply, acquisition_purpose,
    acquisition_reply_status, acquisition_status, connector_credential_use,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;
use crate::broker::ports::{
    AcquisitionCustody, AdmissionLease, AdmittedAcquisition, BrokerAdmission, CustodyReceiptOutcome, KeyPolicy,
    KeyPolicyDecision, KeyPolicyRequest, OriginalReplyPublisher, ReplyPublishError, RestoreFencePort, TenantDirectory,
};
use crate::broker::store::{BrokerStoreConfig, BrokerStores};
use crate::fixtures::{RUNTIME_SERVICE, tenant};

fn project(value: &str) -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: value.to_owned(),
        }),
    }
}

fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: MessageField::some(ConnectionGrantId {
            value: "grant-1".to_owned(),
        }),
        resource_parent: MessageField::some(project("execution")),
    }
}

fn request() -> AcquireCredentialRequest {
    AcquireCredentialRequest {
        r#use: MessageField::some(ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: MessageField::some(grant_ref()),
                    binding_id: MessageField::some(ProxyBindingId {
                        value: "header".to_owned(),
                    }),
                },
            ))),
        }),
        invocation_id: MessageField::some(InvocationId {
            value: "invocation-1".to_owned(),
        }),
        correlation_id: MessageField::some(AuditCorrelationId {
            value: "audit-1".to_owned(),
        }),
        purpose: MessageField::some(AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }),
    }
}

fn acceptance(request: &AcquireCredentialRequest) -> AcquisitionEvidence {
    AcquisitionEvidence {
        r#use: request.r#use.clone(),
        granted_use: MessageField::some(trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse {
            grant_ref: MessageField::some(grant_ref()),
            ..Default::default()
        }),
        invocation_id: request.invocation_id.clone(),
        correlation_id: request.correlation_id.clone(),
        purpose: request.purpose.clone(),
        recipient: MessageField::some(AcquisitionRecipient {
            principal_id: MessageField::some(PrincipalId {
                value: RUNTIME_SERVICE.to_owned(),
            }),
            registration_revision: 1,
            recovery_fence: 1,
            reply_key_sha256: vec![1; 32],
        }),
        deadline: MessageField::some(Timestamp {
            seconds: 4_000_000_000,
            nanos: 0,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn metadata() -> AcquiredAccessMetadata {
    AcquiredAccessMetadata {
        credential_generation: 1,
        valid_until: MessageField::some(Timestamp {
            seconds: 4_000_000_000,
            nanos: 0,
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[derive(Clone)]
struct FakeAdmission {
    acceptance: AcquisitionEvidence,
    deny_reauthorization: bool,
}

impl BrokerAdmission for FakeAdmission {
    type Error = std::io::Error;
    type Lease = FakeLease;

    async fn admit(
        &self,
        context: &AdmissionContext,
        _request: &AcquireCredentialRequest,
    ) -> Result<AdmittedAcquisition<Self::Lease>, Self::Error> {
        let mut acceptance = self.acceptance.clone();
        acceptance.request_digest = MessageField::some(context.request_digest().cloned().unwrap_or_default());
        Ok(AdmittedAcquisition {
            acceptance,
            lease: FakeLease,
        })
    }

    async fn authorize_status(&self, _context: &AdmissionContext) -> Result<(), Self::Error> {
        Ok(())
    }

    async fn reauthorize(
        &self,
        _context: &AdmissionContext,
        _lease: &Self::Lease,
        _acceptance: &AcquisitionEvidence,
    ) -> Result<(), Self::Error> {
        if self.deny_reauthorization {
            return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        }
        Ok(())
    }
}

struct FakeLease;

impl AdmissionLease for FakeLease {
    type Error = Infallible;

    fn require_live(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_secs(60)
    }
}

#[derive(Clone)]
struct FakeCustody {
    metadata: AcquiredAccessMetadata,
    credential: SealedCredentialReply,
}

impl AcquisitionCustody for FakeCustody {
    type Error = Infallible;

    async fn dispatch(&self, dispatch: LiveCustodyDispatch<'_>) -> Result<CustodyDispatchOutcome, Self::Error> {
        Ok(CustodyDispatchOutcome::Acquired(LiveCustodyResult {
            operation: MessageField::some(dispatch.operation().clone()),
            access_metadata: MessageField::some(self.metadata.clone()),
            credential: MessageField::some(self.credential.clone()),
        }))
    }

    async fn receipt(&self, _operation: &CustodyOperationRef) -> Result<CustodyReceiptOutcome, Self::Error> {
        Ok(CustodyReceiptOutcome::Unobserved)
    }
}

struct FakeKeyPolicy;

impl KeyPolicy for FakeKeyPolicy {
    type Error = Infallible;

    async fn recheck(&self, _request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        Ok(KeyPolicyDecision::Eligible)
    }
}

struct FakeTenants(&'static str);

impl TenantDirectory for FakeTenants {
    type Error = Infallible;

    async fn tenant_node(&self, _tenant: &crate::TenantAccount) -> Result<NodeId, Self::Error> {
        Ok(NodeId {
            value: self.0.to_owned(),
        })
    }
}

#[derive(Clone, Default)]
struct FakeFence(Arc<AtomicU64>);

impl RestoreFencePort for FakeFence {
    type Error = Infallible;

    async fn current(&self) -> Result<u64, Self::Error> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Default)]
struct RecordingPublisher {
    published: Vec<SealedCredentialReply>,
}

impl OriginalReplyPublisher for RecordingPublisher {
    async fn publish(&mut self, credential: SealedCredentialReply) -> Result<(), ReplyPublishError> {
        self.published.push(credential);
        Ok(())
    }
}

async fn runtime_with<C>(
    custody: C,
) -> (
    JetStreamTestServer,
    BrokerRuntime<crate::broker::store::AcquisitionStore, FakeAdmission, C, FakeKeyPolicy, FakeTenants, FakeFence>,
    AcquireCredentialRequest,
) {
    let server = JetStreamTestServer::start().await;
    let stores = BrokerStores::open(server.jetstream().await, BrokerStoreConfig::default())
        .await
        .expect("open stores");
    let request = request();
    let runtime = BrokerRuntime::new(
        stores.acquisition,
        FakeAdmission {
            acceptance: acceptance(&request),
            deny_reauthorization: false,
        },
        custody,
        FakeKeyPolicy,
        FakeTenants("node-tenant"),
        FakeFence::default(),
    );
    (server, runtime, request)
}

async fn runtime(
    custody: FakeCustody,
) -> (
    JetStreamTestServer,
    BrokerRuntime<
        crate::broker::store::AcquisitionStore,
        FakeAdmission,
        FakeCustody,
        FakeKeyPolicy,
        FakeTenants,
        FakeFence,
    >,
    AcquireCredentialRequest,
) {
    runtime_with(custody).await
}

fn credential() -> SealedCredentialReply {
    SealedCredentialReply {
        xkey_sealed_reply: vec![7; 64],
    }
}

#[tokio::test]
async fn acquires_publishes_once_and_replays_status() {
    let custody = FakeCustody {
        metadata: metadata(),
        credential: credential(),
    };
    let (_server, runtime, request) = runtime(custody).await;
    let caller = ReleaseCaller::from_route_tokens(tenant().as_str(), "service", RUNTIME_SERVICE).expect("caller");
    let mut publisher = RecordingPublisher::default();

    let status = runtime
        .acquire(&caller, request.clone(), b"original-request", &mut publisher)
        .await
        .expect("acquire");
    assert_eq!(publisher.published, vec![credential()]);
    assert_published(&status);

    let replay = runtime
        .acquire(&caller, request, b"original-request", &mut publisher)
        .await
        .expect("replay");
    assert_eq!(publisher.published.len(), 1, "a replay never republishes");
    assert_published(&replay);

    let acquisition_ref = replay.acquisition_ref.as_option().cloned().expect("ref");
    let status = runtime
        .get(
            &caller,
            GetCredentialAcquisitionRequest {
                acquisition_ref: MessageField::some(acquisition_ref.clone()),
            },
        )
        .await
        .expect("get");
    assert_published(&status);

    let recovered = runtime.recover(&acquisition_ref).await.expect("recover");
    assert_published(&recovered);
}

fn assert_published(status: &AcquisitionStatus) {
    let Some(acquisition_status::Custody::Succeeded(completed)) = status.custody.as_ref() else {
        panic!("expected success");
    };
    assert!(matches!(
        completed.reply.publication,
        Some(acquisition_reply_status::Publication::Published(_))
    ));
}

#[tokio::test]
async fn withdrawal_after_admission_prevents_custody_dispatch() {
    struct UnreachableCustody;

    impl AcquisitionCustody for UnreachableCustody {
        type Error = Infallible;

        async fn dispatch(&self, _dispatch: LiveCustodyDispatch<'_>) -> Result<CustodyDispatchOutcome, Self::Error> {
            panic!("withdrawn authority reached custody");
        }

        async fn receipt(&self, _operation: &CustodyOperationRef) -> Result<CustodyReceiptOutcome, Self::Error> {
            Ok(CustodyReceiptOutcome::Unobserved)
        }
    }

    let (_server, mut runtime, request) = runtime_with(UnreachableCustody).await;
    runtime.admission.deny_reauthorization = true;
    let caller = ReleaseCaller::from_route_tokens(tenant().as_str(), "service", RUNTIME_SERVICE).expect("caller");
    let mut publisher = RecordingPublisher::default();
    let status = runtime
        .acquire(&caller, request, b"original", &mut publisher)
        .await
        .expect("status");
    let Some(acquisition_status::Custody::Failed(failure)) = status.custody else {
        panic!("expected pre-dispatch failure");
    };
    assert_eq!(
        failure.reason.as_known(),
        Some(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED)
    );
    assert!(publisher.published.is_empty());
}

#[tokio::test]
async fn another_replica_preserves_the_live_publication_reservation() {
    struct PausingPublisher {
        entered: Option<oneshot::Sender<()>>,
        resume: Option<oneshot::Receiver<()>>,
    }

    impl OriginalReplyPublisher for PausingPublisher {
        async fn publish(&mut self, _credential: SealedCredentialReply) -> Result<(), ReplyPublishError> {
            self.entered
                .take()
                .expect("single publication")
                .send(())
                .expect("observer");
            self.resume
                .take()
                .expect("resume channel")
                .await
                .expect("resume publication");
            Ok(())
        }
    }

    let custody = FakeCustody {
        metadata: metadata(),
        credential: credential(),
    };
    let (_server, runtime, request) = runtime(custody.clone()).await;
    let observer = BrokerRuntime::new(
        runtime.commands.store().clone(),
        runtime.admission.clone(),
        custody,
        FakeKeyPolicy,
        FakeTenants("node-tenant"),
        runtime.restore_fence.clone(),
    );
    let caller = ReleaseCaller::from_route_tokens(tenant().as_str(), "service", RUNTIME_SERVICE).expect("caller");
    let context = runtime.context(&caller, &request, b"original").await.expect("context");
    let (entered, started) = oneshot::channel();
    let (resume, wait) = oneshot::channel();
    let publish = async move {
        let mut publisher = PausingPublisher {
            entered: Some(entered),
            resume: Some(wait),
        };
        runtime
            .acquire(&caller, request, b"original", &mut publisher)
            .await
            .expect("acquire")
    };
    let recover = async {
        started.await.expect("reply reserved");
        let observed = observer.recover(context.acquisition_ref()).await.expect("recover");
        resume.send(()).expect("live writer");
        observed
    };
    let (published, observed) = tokio::join!(publish, recover);
    let Some(acquisition_status::Custody::Succeeded(completed)) = observed.custody else {
        panic!("expected success");
    };
    assert!(matches!(
        completed.reply.publication,
        Some(acquisition_reply_status::Publication::Reserved(_))
    ));
    assert_published(&published);
}

#[derive(Clone)]
struct ReceiptCustody {
    receipt: CustodyOperationReceipt,
}

impl AcquisitionCustody for ReceiptCustody {
    type Error = Infallible;

    async fn dispatch(&self, _dispatch: LiveCustodyDispatch<'_>) -> Result<CustodyDispatchOutcome, Self::Error> {
        Ok(CustodyDispatchOutcome::Receipt(self.receipt.clone()))
    }

    async fn receipt(&self, _operation: &CustodyOperationRef) -> Result<CustodyReceiptOutcome, Self::Error> {
        Ok(CustodyReceiptOutcome::Receipt(self.receipt.clone()))
    }
}

#[derive(Clone)]
struct UncertainCustody;

impl AcquisitionCustody for UncertainCustody {
    type Error = Infallible;

    async fn dispatch(&self, _dispatch: LiveCustodyDispatch<'_>) -> Result<CustodyDispatchOutcome, Self::Error> {
        Ok(CustodyDispatchOutcome::RequestFailure(
            CustodyRequestFailure::CUSTODY_REQUEST_FAILURE_UNAVAILABLE,
        ))
    }

    async fn receipt(&self, operation: &CustodyOperationRef) -> Result<CustodyReceiptOutcome, Self::Error> {
        Ok(CustodyReceiptOutcome::Receipt(CustodyOperationReceipt {
            operation: MessageField::some(operation.clone()),
            settlement: Some(custody_operation_receipt::Settlement::Succeeded(Box::new(metadata()))),
        }))
    }
}

struct UncertainPublisher;

impl OriginalReplyPublisher for UncertainPublisher {
    async fn publish(&mut self, _credential: SealedCredentialReply) -> Result<(), ReplyPublishError> {
        Err(ReplyPublishError::OutcomeUnknown)
    }
}

#[tokio::test]
async fn a_receipt_only_success_is_withheld_without_material() {
    let (_server, mut runtime, request) = runtime_with(ReceiptCustody {
        receipt: CustodyOperationReceipt::default(),
    })
    .await;
    let caller = ReleaseCaller::from_route_tokens(tenant().as_str(), "service", RUNTIME_SERVICE).expect("caller");
    let context = runtime.context(&caller, &request, b"original").await.expect("context");
    let receipt = CustodyOperationReceipt {
        operation: MessageField::some(custody_operation(context.acquisition_ref())),
        settlement: Some(custody_operation_receipt::Settlement::Succeeded(Box::new(metadata()))),
    };
    runtime.custody.receipt = receipt;
    let mut publisher = RecordingPublisher::default();
    let status = runtime
        .acquire(&caller, request, b"original", &mut publisher)
        .await
        .expect("acquire");
    assert!(publisher.published.is_empty());
    assert_withheld(
        &status,
        ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_RESULT_UNAVAILABLE,
    );
}

#[tokio::test]
async fn another_operations_receipt_cannot_settle_dispatch_or_recovery() {
    let receipt = CustodyOperationReceipt {
        operation: MessageField::some(CustodyOperationRef {
            credential_operation_id: MessageField::some(CredentialOperationId {
                value: "different".to_owned(),
            }),
            ..Default::default()
        }),
        settlement: Some(custody_operation_receipt::Settlement::Succeeded(Box::new(metadata()))),
    };
    let (_server, runtime, request) = runtime_with(ReceiptCustody { receipt }).await;
    let caller = ReleaseCaller::from_route_tokens(tenant().as_str(), "service", RUNTIME_SERVICE).expect("caller");
    let mut publisher = RecordingPublisher::default();
    let status = runtime
        .acquire(&caller, request, b"original", &mut publisher)
        .await
        .expect("status");
    let reference = status.acquisition_ref.as_option().expect("reference");
    let recovered = runtime.recover(reference).await.expect("recover");
    assert_eq!(status, recovered);
    assert!(matches!(
        recovered.custody,
        Some(acquisition_status::Custody::Pending(stage))
            if stage.as_known() == Some(
                trogonai_credential_broker_proto::v1alpha1::AcquisitionPendingStage::ACQUISITION_PENDING_STAGE_CUSTODY_OUTCOME_UNKNOWN
            )
    ));
    assert!(publisher.published.is_empty());
}

#[tokio::test]
async fn recovery_settles_an_uncertain_dispatch_from_the_custody_receipt() {
    let (_server, runtime, request) = runtime_with(UncertainCustody).await;
    let caller = ReleaseCaller::from_route_tokens(tenant().as_str(), "service", RUNTIME_SERVICE).expect("caller");
    let mut publisher = RecordingPublisher::default();
    let status = runtime
        .acquire(&caller, request, b"original", &mut publisher)
        .await
        .expect("acquire");
    match status.custody {
        Some(acquisition_status::Custody::Pending(stage)) => assert_eq!(
            stage.as_known(),
            Some(
                trogonai_credential_broker_proto::v1alpha1::AcquisitionPendingStage::ACQUISITION_PENDING_STAGE_CUSTODY_OUTCOME_UNKNOWN
            )
        ),
        _ => panic!("expected pending custody"),
    }
    let acquisition_ref = status.acquisition_ref.as_option().cloned().expect("ref");
    let recovered = runtime.recover(&acquisition_ref).await.expect("recover");
    assert_withheld(
        &recovered,
        ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_RESULT_UNAVAILABLE,
    );
}

#[tokio::test]
async fn an_unconfirmed_transport_publish_is_recorded_as_unknown() {
    let custody = FakeCustody {
        metadata: metadata(),
        credential: credential(),
    };
    let (_server, runtime, request) = runtime(custody).await;
    let caller = ReleaseCaller::from_route_tokens(tenant().as_str(), "service", RUNTIME_SERVICE).expect("caller");
    let status = runtime
        .acquire(&caller, request, b"original", &mut UncertainPublisher)
        .await
        .expect("acquire");
    let Some(acquisition_status::Custody::Succeeded(completed)) = status.custody.as_ref() else {
        panic!("expected success");
    };
    assert!(matches!(
        completed.reply.publication,
        Some(acquisition_reply_status::Publication::OutcomeUnknown(_))
    ));
}

fn assert_withheld(status: &AcquisitionStatus, reason: ReplyWithholdingReason) {
    let Some(acquisition_status::Custody::Succeeded(completed)) = status.custody.as_ref() else {
        panic!("expected success");
    };
    match completed.reply.publication.as_ref() {
        Some(acquisition_reply_status::Publication::Withheld(actual)) => {
            assert_eq!(actual.as_known(), Some(reason));
        }
        other => panic!("expected withheld, got {other:?}"),
    }
}

#[tokio::test]
async fn changed_request_bytes_are_an_invocation_conflict() {
    let custody = FakeCustody {
        metadata: metadata(),
        credential: credential(),
    };
    let (_server, runtime, request) = runtime(custody).await;
    let caller = ReleaseCaller::from_route_tokens(tenant().as_str(), "service", RUNTIME_SERVICE).expect("caller");
    let mut publisher = RecordingPublisher::default();
    runtime
        .acquire(&caller, request.clone(), b"original", &mut publisher)
        .await
        .expect("acquire");
    let failure = runtime
        .acquire(&caller, request, b"changed", &mut publisher)
        .await
        .expect_err("conflict");
    assert_eq!(
        failure.reason.as_known(),
        Some(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_INVOCATION_CONFLICT)
    );
}

#[tokio::test]
async fn an_acquisition_cannot_publish_across_a_restore_fence_advance() {
    struct RestoringCustody {
        inner: FakeCustody,
        fence: FakeFence,
    }

    impl AcquisitionCustody for RestoringCustody {
        type Error = Infallible;

        async fn dispatch(&self, dispatch: LiveCustodyDispatch<'_>) -> Result<CustodyDispatchOutcome, Self::Error> {
            let result = self.inner.dispatch(dispatch).await?;
            self.fence.0.fetch_add(1, Ordering::SeqCst);
            Ok(result)
        }

        async fn receipt(&self, operation: &CustodyOperationRef) -> Result<CustodyReceiptOutcome, Self::Error> {
            self.inner.receipt(operation).await
        }
    }

    let fence = FakeFence::default();
    let custody = RestoringCustody {
        inner: FakeCustody {
            metadata: metadata(),
            credential: credential(),
        },
        fence: fence.clone(),
    };
    let (_server, runtime, request) = runtime_with(custody).await;
    let runtime = BrokerRuntime {
        restore_fence: fence,
        ..runtime
    };
    let caller = ReleaseCaller::from_route_tokens(tenant().as_str(), "service", RUNTIME_SERVICE).expect("caller");
    let mut publisher = RecordingPublisher::default();
    let status = runtime
        .acquire(&caller, request, b"original", &mut publisher)
        .await
        .expect("status");
    assert!(publisher.published.is_empty());
    assert_withheld(
        &status,
        ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_AUTHORITY_CHANGED,
    );
}

#[tokio::test]
async fn status_lookup_cannot_cross_the_authoritative_tenant_mapping() {
    let custody = FakeCustody {
        metadata: metadata(),
        credential: credential(),
    };
    let (_server, runtime, request) = runtime(custody).await;
    let caller = ReleaseCaller::from_route_tokens(tenant().as_str(), "service", RUNTIME_SERVICE).expect("caller");
    let status = runtime
        .acquire(&caller, request, b"original", &mut RecordingPublisher::default())
        .await
        .expect("acquire");
    let foreign = BrokerRuntime {
        tenants: FakeTenants("another-tenant"),
        ..runtime
    };
    let error = foreign
        .get(
            &caller,
            GetCredentialAcquisitionRequest {
                acquisition_ref: status.acquisition_ref,
            },
        )
        .await
        .expect_err("deny cross-tenant status");
    assert_eq!(
        error.reason.as_known(),
        Some(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED)
    );
}
