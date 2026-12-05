//! The broker runtime.
//!
//! Acquisition state is authoritative in JetStream. The runtime admits the
//! caller before any material selection, appends the custody dispatch intent
//! before dispatch, reconciles lost outcomes from custody receipts, and
//! reserves the one original reply before invoking the transport callback.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use buffa::MessageField;
use sha2::{Digest, Sha256};
use trogon_decider_runtime::{CommandExecution, StreamAppend, StreamRead};
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_proto::secrets::broker::custody::v1alpha1::{
    CustodyOperationReceipt, CustodyOperationRef, CustodyRequestFailure, custody_operation_receipt,
};
use trogonai_proto::secrets::broker::state::v1alpha1::acquisition::Phase;
use trogonai_proto::secrets::broker::state::v1alpha1::successful_acquisition::Reply;
use trogonai_proto::secrets::broker::v1alpha1::{
    AbortedAcquisitionDispatch, AcquireCredentialRequest, AcquiredAccessMetadata, AcquisitionAcceptance,
    AcquisitionFailure, AcquisitionFailureReason, AcquisitionFailureRecord, AcquisitionId, AcquisitionRef,
    AcquisitionStatus, CustodyAcquisitionFailure, GetCredentialAcquisitionRequest, ReplyWithholdingReason,
    SealedCredentialReply, acquisition_failure_record,
};

use super::acquisition::{
    AcceptAcquisition, AcquisitionState, RecordDispatch, RecordFailed, RecordOutcomeUnknown, RecordReplyOutcomeUnknown,
    RecordReplyPublished, RecordReplyWithheld, RecordSucceeded, ReserveReply, WithholdAwaitingReply, read_acquisition,
};
use super::ports::{
    AcquisitionCustody, AdmissionContext, AdmissionLease, BrokerAdmission, CustodyDispatchOutcome,
    CustodyReceiptOutcome, KeyPolicy, KeyPolicyDecision, KeyPolicyRequest, OriginalReplyPublisher, ReplyPublishError,
    RestoreFencePort, TenantDirectory, acquisition_failure,
};
use super::store::acquisition_stream_id;
use crate::ReleaseCaller;

const ACQUISITION_ID_CONTEXT: &str = "trogon/credential-broker/acquisition/v1";
const CUSTODY_OPERATION_CONTEXT: &str = "trogon/credential-broker/custody-operation/v1";

#[derive(Clone, Copy, Debug)]
struct PublishRight {
    fence: u64,
}

/// One live dispatch right, created after the original writer observes its
/// successful event append and revalidates authority.
pub struct LiveCustodyDispatch<'a> {
    operation: &'a CustodyOperationRef,
}

impl LiveCustodyDispatch<'_> {
    /// The exact operation recorded in the write-ahead event.
    pub fn operation(&self) -> &CustodyOperationRef {
        self.operation
    }
}

/// The acquisition runtime.
pub struct BrokerRuntime<S, A, C, K, T, F, Cl = SystemClock> {
    store: S,
    admission: A,
    custody: C,
    key_policy: K,
    tenants: T,
    restore_fence: F,
    publish_rights: Arc<Mutex<HashMap<String, PublishRight>>>,
    clock: Cl,
}

impl<S, A, C, K, T, F> BrokerRuntime<S, A, C, K, T, F, SystemClock> {
    /// Wires the runtime to its ports.
    pub fn new(store: S, admission: A, custody: C, key_policy: K, tenants: T, restore_fence: F) -> Self {
        Self {
            store,
            admission,
            custody,
            key_policy,
            tenants,
            restore_fence,
            publish_rights: Arc::new(Mutex::new(HashMap::new())),
            clock: SystemClock,
        }
    }
}

impl<S, A, C, K, T, F, Cl> BrokerRuntime<S, A, C, K, T, F, Cl> {
    /// Uses a caller-supplied wall clock.
    pub fn with_clock(mut self, clock: Cl) -> Self {
        self.clock = clock;
        self
    }
}

impl<S, A, C, K, T, F, Cl> BrokerRuntime<S, A, C, K, T, F, Cl>
where
    S: StreamRead<str> + StreamAppend<str>,
    A: BrokerAdmission,
    C: AcquisitionCustody,
    K: KeyPolicy,
    T: TenantDirectory,
    F: RestoreFencePort,
    Cl: EpochClock,
{
    /// Acquires provider access for one admitted invocation.
    ///
    /// The original request is the only path that can publish material. A
    /// retry of the same request receives redacted status.
    pub async fn acquire<P>(
        &self,
        caller: &ReleaseCaller,
        request: AcquireCredentialRequest,
        original_payload: &[u8],
        reply: &mut P,
    ) -> Result<AcquisitionStatus, AcquisitionFailure>
    where
        P: OriginalReplyPublisher,
    {
        let context = self.context(caller, &request, original_payload).await?;
        let stream_id = acquisition_stream_id(context.acquisition_ref())
            .map_err(|_| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;

        if let Ok(Some(_)) = self.load_acquisition(&stream_id).await {
            return self.existing_status(&context, &stream_id).await;
        }

        let fence = self.restore_fence.current().await.map_err(|_| {
            acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_CUSTODY_UNAVAILABLE)
        })?;
        let admitted = self
            .admission
            .admit(&context, &request)
            .await
            .map_err(|_| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        if !context.can_call(&admitted.acceptance) || !acceptance_matches(&context, &request, &admitted.acceptance) {
            return Err(acquisition_failure(
                AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED,
            ));
        }
        let acceptance = admitted.acceptance;
        let lease = admitted.lease;

        let accepted = AcceptAcquisition {
            stream_id: stream_id.clone(),
            acquisition_ref: context.acquisition_ref().clone(),
            acceptance: acceptance.clone(),
        };
        if CommandExecution::new(&self.store, &accepted).execute().await.is_err() {
            return self.existing_status(&context, &stream_id).await;
        }

        let operation = custody_operation(context.acquisition_ref());
        let dispatch =
            RecordDispatch {
                stream_id: stream_id.clone(),
                acquisition_ref: context.acquisition_ref().clone(),
                credential_operation_id: operation.credential_operation_id.as_option().cloned().ok_or_else(|| {
                    acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_INTERNAL)
                })?,
            };
        if CommandExecution::new(&self.store, &dispatch).execute().await.is_err() {
            // A lost append acknowledgement is not permission to dispatch.
            return self.status_of(&stream_id).await;
        }
        if self.admission.reauthorize(&context, &lease, &acceptance).await.is_err()
            || !self.restore_fence.current().await.is_ok_and(|current| current == fence)
            || lease.require_live().is_err()
            || Instant::now() >= lease.deadline()
            || timestamp_reached(acceptance.deadline.as_option(), self.clock.system_time())
        {
            return self
                .settle_request_failure(
                    &stream_id,
                    &context,
                    &operation,
                    CustodyRequestFailure::CUSTODY_REQUEST_FAILURE_DENIED,
                )
                .await;
        }

        match self
            .custody
            .dispatch(LiveCustodyDispatch { operation: &operation })
            .await
        {
            Ok(CustodyDispatchOutcome::Acquired(live)) => {
                if live.operation.as_option() != Some(&operation) {
                    self.record_outcome_unknown(&stream_id, context.acquisition_ref(), &operation)
                        .await;
                    return self.status_of(&stream_id).await;
                }
                let Some(metadata) = live.access_metadata.as_option().cloned() else {
                    self.record_outcome_unknown(&stream_id, context.acquisition_ref(), &operation)
                        .await;
                    return self.status_of(&stream_id).await;
                };
                let Some(credential) = live.credential.as_option().cloned() else {
                    self.record_outcome_unknown(&stream_id, context.acquisition_ref(), &operation)
                        .await;
                    return self.status_of(&stream_id).await;
                };
                let succeeded = RecordSucceeded {
                    stream_id: stream_id.clone(),
                    acquisition_ref: context.acquisition_ref().clone(),
                    credential_operation_id: operation.credential_operation_id.as_option().cloned().ok_or_else(
                        || acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_INTERNAL),
                    )?,
                    access_metadata: metadata.clone(),
                };
                if CommandExecution::new(&self.store, &succeeded).execute().await.is_err() {
                    return self.status_of(&stream_id).await;
                }
                self.publish_success(
                    &context,
                    &acceptance,
                    &lease,
                    &stream_id,
                    &operation,
                    fence,
                    metadata,
                    credential,
                    reply,
                )
                .await
            }
            Ok(CustodyDispatchOutcome::Receipt(receipt)) => {
                self.settle_receipt(&context, &stream_id, &operation, receipt).await
            }
            Ok(CustodyDispatchOutcome::RequestFailure(failure)) => {
                self.settle_request_failure(&stream_id, &context, &operation, failure)
                    .await
            }
            Err(_) => {
                self.record_outcome_unknown(&stream_id, context.acquisition_ref(), &operation)
                    .await;
                self.status_of(&stream_id).await
            }
        }
    }

    /// Returns metadata-only acquisition status.
    pub async fn get(
        &self,
        caller: &ReleaseCaller,
        request: GetCredentialAcquisitionRequest,
    ) -> Result<AcquisitionStatus, AcquisitionFailure> {
        let acquisition_ref = request
            .acquisition_ref
            .as_option()
            .ok_or_else(|| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        let tenant = self
            .tenants
            .tenant_node(caller.tenant())
            .await
            .map_err(|_| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        if acquisition_ref.tenant_id.as_option() != Some(&tenant) {
            return Err(acquisition_failure(
                AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED,
            ));
        }
        let context = AdmissionContext::for_status(caller.clone(), acquisition_ref.clone());
        self.admission
            .authorize_status(&context)
            .await
            .map_err(|_| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        let stream_id = acquisition_stream_id(acquisition_ref)
            .map_err(|_| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        let state = self
            .load_acquisition(&stream_id)
            .await?
            .ok_or_else(|| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        if state.acquisition_ref() != Some(acquisition_ref) {
            return Err(acquisition_failure(
                AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED,
            ));
        }
        state
            .status()
            .ok_or_else(|| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))
    }

    /// Reconciles a lost custody or publication outcome from authoritative
    /// receipts. Recovery never dispatches or republishes.
    pub async fn recover(&self, acquisition_ref: &AcquisitionRef) -> Result<AcquisitionStatus, AcquisitionFailure> {
        let stream_id = acquisition_stream_id(acquisition_ref)
            .map_err(|_| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        let state = self
            .load_acquisition(&stream_id)
            .await?
            .ok_or_else(|| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        if state.acquisition_ref() != Some(acquisition_ref) {
            return Err(acquisition_failure(
                AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED,
            ));
        }
        let acquisition = state
            .present()
            .ok_or_else(|| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        let deadline = acquisition
            .acceptance
            .as_option()
            .and_then(|acceptance| acceptance.deadline.as_option());
        let deadline_reached = timestamp_reached(deadline, self.clock.system_time());
        let phase = acquisition.phase.as_ref();
        let operation = match phase {
            Some(Phase::OutcomeUnknown(operation)) => Some(operation),
            Some(Phase::Dispatched(operation)) if deadline_reached => Some(operation),
            _ => None,
        };
        if let Some(operation) = operation {
            let operation = CustodyOperationRef {
                acquisition_ref: MessageField::some(acquisition_ref.clone()),
                credential_operation_id: MessageField::some((**operation).clone()),
            };
            if let Ok(CustodyReceiptOutcome::Receipt(receipt)) = self.custody.receipt(&operation).await {
                self.settle_receipt_for_recovery(&stream_id, acquisition_ref, &operation, receipt)
                    .await;
            }
        }
        let state = self
            .load_acquisition(&stream_id)
            .await?
            .ok_or_else(|| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        if deadline_reached
            && let Some(Phase::Succeeded(success)) = state.present().and_then(|acquisition| acquisition.phase.as_ref())
        {
            match success.reply.as_ref() {
                Some(Reply::ReplyReserved(_)) if !self.has_publish_right(&stream_id).await => {
                    let command = RecordReplyOutcomeUnknown {
                        stream_id: stream_id.clone(),
                        acquisition_ref: acquisition_ref.clone(),
                    };
                    let _ = CommandExecution::new(&self.store, &command).execute().await;
                }
                Some(Reply::AwaitingReply(_)) if !self.has_publish_right(&stream_id).await => {
                    self.record_withheld_if_awaiting(
                        &stream_id,
                        acquisition_ref,
                        ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_RESULT_UNAVAILABLE,
                    )
                    .await;
                }
                _ => {}
            }
        }
        self.status_of(&stream_id).await
    }

    async fn context(
        &self,
        caller: &ReleaseCaller,
        request: &AcquireCredentialRequest,
        original_payload: &[u8],
    ) -> Result<AdmissionContext, AcquisitionFailure> {
        let denied = || acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED);
        let use_ref = request.r#use.as_option().ok_or_else(denied)?;
        let invocation = request.invocation_id.as_option().ok_or_else(denied)?;
        if request.correlation_id.as_option().is_none()
            || request
                .purpose
                .as_option()
                .is_none_or(|purpose| purpose.purpose.is_none())
        {
            return Err(denied());
        }
        let grant_ref = match use_ref.binding.as_ref().ok_or_else(denied)? {
            trogonai_proto::secrets::broker::v1alpha1::connector_credential_use::Binding::HttpProxy(binding) => {
                binding.grant_ref.as_option().ok_or_else(denied)?
            }
            trogonai_proto::secrets::broker::v1alpha1::connector_credential_use::Binding::McpSession(binding) => {
                binding.grant_ref.as_option().ok_or_else(denied)?
            }
        };
        let project = grant_ref
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .ok_or_else(denied)?;
        let grant_id = grant_ref.grant_id.as_option().ok_or_else(denied)?;
        let tenant = self.tenants.tenant_node(caller.tenant()).await.map_err(|_| denied())?;
        let acquisition_id = derive_acquisition_id(&tenant.value, &project.value, &grant_id.value, &invocation.value);
        let acquisition_ref = AcquisitionRef {
            tenant_id: MessageField::some(tenant),
            resource_parent: MessageField::some(grant_ref.resource_parent.as_option().cloned().ok_or_else(denied)?),
            acquisition_id: MessageField::some(AcquisitionId {
                sha256: acquisition_id.to_vec(),
            }),
        };
        let request_digest = trogonai_proto::connections::types::v1alpha1::Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(original_payload).to_vec(),
        };
        Ok(AdmissionContext::new(caller.clone(), acquisition_ref, request_digest))
    }

    async fn load_acquisition(&self, stream_id: &str) -> Result<Option<AcquisitionState>, AcquisitionFailure> {
        read_acquisition(&self.store, stream_id).await
    }

    async fn existing_status(
        &self,
        context: &AdmissionContext,
        stream_id: &str,
    ) -> Result<AcquisitionStatus, AcquisitionFailure> {
        self.admission
            .authorize_status(context)
            .await
            .map_err(|_| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        let state = self
            .load_acquisition(stream_id)
            .await?
            .ok_or_else(|| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        if state.acquisition_ref() != Some(context.acquisition_ref()) {
            return Err(acquisition_failure(
                AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED,
            ));
        }
        let acceptance = state
            .present()
            .and_then(|acquisition| acquisition.acceptance.as_option())
            .ok_or_else(|| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))?;
        if acceptance.request_digest.as_option() != context.request_digest() {
            return Err(acquisition_failure(
                AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_INVOCATION_CONFLICT,
            ));
        }
        state
            .status()
            .ok_or_else(|| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))
    }

    async fn status_of(&self, stream_id: &str) -> Result<AcquisitionStatus, AcquisitionFailure> {
        self.load_acquisition(stream_id)
            .await?
            .and_then(|state| state.status())
            .ok_or_else(|| acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED))
    }

    async fn record_outcome_unknown(
        &self,
        stream_id: &str,
        acquisition_ref: &AcquisitionRef,
        operation: &CustodyOperationRef,
    ) {
        let Some(operation_id) = operation.credential_operation_id.as_option().cloned() else {
            return;
        };
        let command = RecordOutcomeUnknown {
            stream_id: stream_id.to_owned(),
            acquisition_ref: acquisition_ref.clone(),
            credential_operation_id: operation_id,
        };
        let _ = CommandExecution::new(&self.store, &command).execute().await;
    }

    async fn settle_receipt(
        &self,
        context: &AdmissionContext,
        stream_id: &str,
        operation: &CustodyOperationRef,
        receipt: CustodyOperationReceipt,
    ) -> Result<AcquisitionStatus, AcquisitionFailure> {
        if receipt.operation.as_option() != Some(operation) {
            self.record_outcome_unknown(stream_id, context.acquisition_ref(), operation)
                .await;
            return self.status_of(stream_id).await;
        }
        match receipt.settlement.as_ref() {
            Some(custody_operation_receipt::Settlement::Succeeded(metadata)) => {
                let command = RecordSucceeded {
                    stream_id: stream_id.to_owned(),
                    acquisition_ref: context.acquisition_ref().clone(),
                    credential_operation_id: operation.credential_operation_id.as_option().cloned().ok_or_else(
                        || acquisition_failure(AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_INTERNAL),
                    )?,
                    access_metadata: (**metadata).clone(),
                };
                let _ = CommandExecution::new(&self.store, &command).execute().await;
                // This path has no sealed material, so it cannot publish.
                self.record_withheld_if_awaiting(
                    stream_id,
                    context.acquisition_ref(),
                    ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_RESULT_UNAVAILABLE,
                )
                .await;
            }
            Some(custody_operation_receipt::Settlement::Failed(failure)) => {
                self.record_custody_failure(stream_id, context.acquisition_ref(), operation, failure)
                    .await;
            }
            _ => {}
        }
        self.status_of(stream_id).await
    }

    async fn settle_receipt_for_recovery(
        &self,
        stream_id: &str,
        acquisition_ref: &AcquisitionRef,
        operation: &CustodyOperationRef,
        receipt: CustodyOperationReceipt,
    ) {
        if receipt.operation.as_option() != Some(operation) {
            return;
        }
        match receipt.settlement.as_ref() {
            Some(custody_operation_receipt::Settlement::Succeeded(metadata)) => {
                let Some(operation_id) = operation.credential_operation_id.as_option().cloned() else {
                    return;
                };
                let command = RecordSucceeded {
                    stream_id: stream_id.to_owned(),
                    acquisition_ref: acquisition_ref.clone(),
                    credential_operation_id: operation_id,
                    access_metadata: (**metadata).clone(),
                };
                if CommandExecution::new(&self.store, &command).execute().await.is_ok() {
                    self.record_withheld_if_awaiting(
                        stream_id,
                        acquisition_ref,
                        ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_RESULT_UNAVAILABLE,
                    )
                    .await;
                }
            }
            Some(custody_operation_receipt::Settlement::Failed(failure)) => {
                self.record_custody_failure(stream_id, acquisition_ref, operation, failure)
                    .await;
            }
            _ => {}
        }
    }

    async fn record_custody_failure(
        &self,
        stream_id: &str,
        acquisition_ref: &AcquisitionRef,
        operation: &CustodyOperationRef,
        failure: &AcquisitionFailure,
    ) {
        let Some(operation_id) = operation.credential_operation_id.as_option().cloned() else {
            return;
        };
        let command = RecordFailed {
            stream_id: stream_id.to_owned(),
            acquisition_ref: acquisition_ref.clone(),
            failure: AcquisitionFailureRecord {
                origin: Some(acquisition_failure_record::Origin::Custody(Box::new(
                    CustodyAcquisitionFailure {
                        credential_operation_id: MessageField::some(operation_id),
                        failure: MessageField::some(failure.clone()),
                    },
                ))),
            },
        };
        let _ = CommandExecution::new(&self.store, &command).execute().await;
    }

    async fn settle_request_failure(
        &self,
        stream_id: &str,
        context: &AdmissionContext,
        operation: &CustodyOperationRef,
        failure: CustodyRequestFailure,
    ) -> Result<AcquisitionStatus, AcquisitionFailure> {
        let Some(operation_id) = operation.credential_operation_id.as_option().cloned() else {
            return self.status_of(stream_id).await;
        };
        match failure {
            CustodyRequestFailure::CUSTODY_REQUEST_FAILURE_DENIED => {
                let command = RecordFailed {
                    stream_id: stream_id.to_owned(),
                    acquisition_ref: context.acquisition_ref().clone(),
                    failure: AcquisitionFailureRecord {
                        origin: Some(acquisition_failure_record::Origin::DispatchAborted(Box::new(
                            AbortedAcquisitionDispatch {
                                credential_operation_id: MessageField::some(operation_id),
                                failure: MessageField::some(acquisition_failure(
                                    AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED,
                                )),
                            },
                        ))),
                    },
                };
                let _ = CommandExecution::new(&self.store, &command).execute().await;
            }
            _ => {
                self.record_outcome_unknown(stream_id, context.acquisition_ref(), operation)
                    .await;
            }
        }
        self.status_of(stream_id).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn publish_success<P>(
        &self,
        context: &AdmissionContext,
        acceptance: &AcquisitionAcceptance,
        lease: &A::Lease,
        stream_id: &str,
        operation: &CustodyOperationRef,
        fence: u64,
        metadata: AcquiredAccessMetadata,
        credential: SealedCredentialReply,
        reply: &mut P,
    ) -> Result<AcquisitionStatus, AcquisitionFailure>
    where
        P: OriginalReplyPublisher,
    {
        if let Err(reason) = self
            .publication_allowed(context, acceptance, lease, operation, &metadata)
            .await
        {
            self.record_withheld(stream_id, context.acquisition_ref(), reason).await;
            return self.status_of(stream_id).await;
        }
        if !self.restore_fence.current().await.is_ok_and(|current| current == fence) {
            self.record_withheld(
                stream_id,
                context.acquisition_ref(),
                ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_AUTHORITY_CHANGED,
            )
            .await;
            return self.status_of(stream_id).await;
        }

        let reserve = ReserveReply {
            stream_id: stream_id.to_owned(),
            acquisition_ref: context.acquisition_ref().clone(),
        };
        if CommandExecution::new(&self.store, &reserve).execute().await.is_err() {
            return self.status_of(stream_id).await;
        }

        self.publish_rights
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(stream_id.to_owned(), PublishRight { fence });

        let admission = self
            .publication_allowed(context, acceptance, lease, operation, &metadata)
            .await;
        let refusal = match admission {
            Err(reason) => Some(reason),
            Ok(()) if !self.has_publish_right(stream_id).await => {
                Some(ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_AUTHORITY_CHANGED)
            }
            Ok(()) => self.check_publication_deadlines(acceptance, lease, &metadata).err(),
        };
        if let Some(reason) = refusal {
            self.publish_rights
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(stream_id);
            self.record_withheld(stream_id, context.acquisition_ref(), reason).await;
            return self.status_of(stream_id).await;
        }

        match reply.publish(credential).await {
            Ok(()) => {
                self.publish_rights
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(stream_id);
                let command = RecordReplyPublished {
                    stream_id: stream_id.to_owned(),
                    acquisition_ref: context.acquisition_ref().clone(),
                };
                let _ = CommandExecution::new(&self.store, &command).execute().await;
            }
            Err(ReplyPublishError::NotSent(reason)) => {
                self.publish_rights
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(stream_id);
                self.record_withheld(stream_id, context.acquisition_ref(), reason).await;
            }
            Err(ReplyPublishError::OutcomeUnknown) => {
                self.publish_rights
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(stream_id);
                let command = RecordReplyOutcomeUnknown {
                    stream_id: stream_id.to_owned(),
                    acquisition_ref: context.acquisition_ref().clone(),
                };
                let _ = CommandExecution::new(&self.store, &command).execute().await;
            }
        }
        self.status_of(stream_id).await
    }

    async fn publication_allowed(
        &self,
        context: &AdmissionContext,
        acceptance: &AcquisitionAcceptance,
        lease: &A::Lease,
        operation: &CustodyOperationRef,
        metadata: &AcquiredAccessMetadata,
    ) -> Result<(), ReplyWithholdingReason> {
        if lease.require_live().is_err()
            || !context.can_call(acceptance)
            || !context.verify_recipient(acceptance.recipient.as_option())
        {
            return Err(ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_AUTHORITY_CHANGED);
        }
        self.admission
            .reauthorize(context, lease, acceptance)
            .await
            .map_err(|_| ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_AUTHORITY_CHANGED)?;
        self.check_publication_deadlines(acceptance, lease, metadata)?;
        let tenant_id = context
            .acquisition_ref()
            .tenant_id
            .as_option()
            .cloned()
            .ok_or(ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_RESULT_UNAVAILABLE)?;
        let operation_id = operation
            .credential_operation_id
            .as_option()
            .cloned()
            .ok_or(ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_RESULT_UNAVAILABLE)?;
        let correlation_id = acceptance
            .correlation_id
            .as_option()
            .cloned()
            .ok_or(ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_RESULT_UNAVAILABLE)?;
        match self
            .key_policy
            .recheck(KeyPolicyRequest {
                tenant_id,
                acquisition_ref: context.acquisition_ref().clone(),
                credential_operation_id: operation_id,
                credential_generation: metadata.credential_generation,
                correlation_id,
            })
            .await
        {
            Ok(KeyPolicyDecision::Eligible) => self.check_publication_deadlines(acceptance, lease, metadata),
            Ok(KeyPolicyDecision::Denied) => Err(ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_AUTHORITY_CHANGED),
            Err(_) => Err(ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_RESULT_UNAVAILABLE),
        }
    }

    fn check_publication_deadlines(
        &self,
        acceptance: &AcquisitionAcceptance,
        lease: &A::Lease,
        metadata: &AcquiredAccessMetadata,
    ) -> Result<(), ReplyWithholdingReason> {
        if lease.require_live().is_err() {
            return Err(ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_AUTHORITY_CHANGED);
        }
        let now = self.clock.system_time();
        if Instant::now() >= lease.deadline() || timestamp_reached(acceptance.deadline.as_option(), now) {
            return Err(ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_DEADLINE_EXCEEDED);
        }
        if timestamp_reached(metadata.valid_until.as_option(), now) {
            return Err(ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_ACCESS_EXPIRED);
        }
        Ok(())
    }

    async fn record_withheld(&self, stream_id: &str, acquisition_ref: &AcquisitionRef, reason: ReplyWithholdingReason) {
        let command = RecordReplyWithheld {
            stream_id: stream_id.to_owned(),
            acquisition_ref: acquisition_ref.clone(),
            reason,
        };
        let _ = CommandExecution::new(&self.store, &command).execute().await;
    }

    async fn record_withheld_if_awaiting(
        &self,
        stream_id: &str,
        acquisition_ref: &AcquisitionRef,
        reason: ReplyWithholdingReason,
    ) {
        let command = WithholdAwaitingReply {
            stream_id: stream_id.to_owned(),
            acquisition_ref: acquisition_ref.clone(),
            reason,
        };
        let _ = CommandExecution::new(&self.store, &command).execute().await;
    }

    async fn has_publish_right(&self, stream_id: &str) -> bool {
        let right = self
            .publish_rights
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(stream_id)
            .copied();
        let Some(right) = right else {
            return false;
        };
        self.restore_fence
            .current()
            .await
            .is_ok_and(|fence| fence == right.fence)
    }
}

fn acceptance_matches(
    context: &AdmissionContext,
    request: &AcquireCredentialRequest,
    acceptance: &AcquisitionAcceptance,
) -> bool {
    acceptance.r#use.as_option() == request.r#use.as_option()
        && acceptance.invocation_id.as_option() == request.invocation_id.as_option()
        && acceptance.correlation_id.as_option() == request.correlation_id.as_option()
        && acceptance.purpose.as_option() == request.purpose.as_option()
        && acceptance.request_digest.as_option() == context.request_digest()
        && acceptance
            .granted_use
            .as_option()
            .and_then(|granted| granted.grant_ref.as_option())
            == request
                .r#use
                .as_option()
                .and_then(|use_ref| match use_ref.binding.as_ref()? {
                    trogonai_proto::secrets::broker::v1alpha1::connector_credential_use::Binding::HttpProxy(
                        binding,
                    ) => binding.grant_ref.as_option(),
                    trogonai_proto::secrets::broker::v1alpha1::connector_credential_use::Binding::McpSession(
                        binding,
                    ) => binding.grant_ref.as_option(),
                })
}

fn derive_acquisition_id(tenant: &str, project: &str, grant: &str, invocation: &str) -> [u8; 32] {
    let mut input = Vec::new();
    push_lp(&mut input, ACQUISITION_ID_CONTEXT.as_bytes());
    push_lp(&mut input, tenant.as_bytes());
    push_lp(&mut input, project.as_bytes());
    push_lp(&mut input, grant.as_bytes());
    push_lp(&mut input, invocation.as_bytes());
    Sha256::digest(&input).into()
}

fn custody_operation(acquisition_ref: &AcquisitionRef) -> CustodyOperationRef {
    let mut input = Vec::new();
    push_lp(&mut input, CUSTODY_OPERATION_CONTEXT.as_bytes());
    if let Some(acquisition_id) = acquisition_ref.acquisition_id.as_option() {
        push_lp(&mut input, &acquisition_id.sha256);
    }
    let digest = Sha256::digest(&input);
    CustodyOperationRef {
        acquisition_ref: MessageField::some(acquisition_ref.clone()),
        credential_operation_id: MessageField::some(
            trogonai_proto::connections::types::v1alpha1::CredentialOperationId {
                value: format!("custody-{}", super::store::hex(&digest)),
            },
        ),
    }
}

fn push_lp(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn timestamp_reached(timestamp: Option<&buffa_types::google::protobuf::Timestamp>, now: SystemTime) -> bool {
    let Some(timestamp) = timestamp else {
        return true;
    };
    if timestamp.seconds < 0 || !(0..1_000_000_000).contains(&timestamp.nanos) {
        return true;
    }
    let nanos = timestamp.nanos as u32;
    let at = UNIX_EPOCH.checked_add(Duration::new(timestamp.seconds as u64, nanos));
    at.is_none_or(|at| now >= at)
}

#[cfg(test)]
mod tests;
