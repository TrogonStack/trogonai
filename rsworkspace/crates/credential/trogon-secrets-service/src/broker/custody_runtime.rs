//! The custody operation runtime.
//!
//! Dispatch authorizes the caller before any material selection, claims the
//! operation in JetStream, rechecks key policy before and after the material
//! operation, and only returns a sealed result after durable success. A
//! duplicate dispatch returns the metadata receipt and never re-reads
//! material.

use buffa::MessageField;
use trogon_decider_runtime::{
    CommandExecution, EventDecodeOutcome, Evolve, ReadFrom, ReadStreamRequest, StreamAppend, StreamRead,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{
    CredentialRefreshRef, CustodyOperationReceipt, CustodyOperationRef, CustodyRequestFailure, LiveCustodyResult,
};
use trogonai_credential_broker_proto::v1alpha1::AcquisitionFailureReason;

use super::codec::CustodyOperationEventEnvelope;
use super::custody::{
    ClaimCustodyOperation, CustodyOperationState, LinkCustodyRefresh, RecordCustodyFailed, RecordCustodyOutcomeUnknown,
    RecordCustodySucceeded, ReserveConsumptiveExchange,
};
use super::ports::{
    CustodyAdmission, CustodyCallContext, CustodyDispatchOutcome, CustodyMaterial, CustodyMaterialRequest,
    CustodyOperationWriter, CustodyReceiptOutcome, KeyPolicy, KeyPolicyDecision, KeyPolicyRequest, acquisition_failure,
};
use super::store::{CustodyStore, custody_stream_id};

/// The custody operation runtime.
pub struct CustodyRuntime<S, A, M, K> {
    store: S,
    admission: A,
    material: M,
    key_policy: K,
}

impl<S, A, M, K> CustodyRuntime<S, A, M, K> {
    /// Wires the custody runtime to its ports.
    pub fn new(store: S, admission: A, material: M, key_policy: K) -> Self {
        Self {
            store,
            admission,
            material,
            key_policy,
        }
    }
}

impl<S, A, M, K> CustodyRuntime<S, A, M, K>
where
    S: StreamRead<str> + StreamAppend<str>,
    A: CustodyAdmission,
    M: CustodyMaterial,
    K: KeyPolicy,
{
    /// Dispatches the exact committed custody operation.
    pub(super) async fn dispatch(
        &self,
        context: CustodyCallContext,
    ) -> Result<CustodyDispatchOutcome, CustodyRuntimeError> {
        let stream_id = custody_stream_id(&context.operation).map_err(|_| CustodyRuntimeError::InvalidOperation)?;
        if let Some(state) = self.load(&stream_id).await? {
            if state.operation_ref() != Some(&context.operation) {
                return Ok(CustodyDispatchOutcome::RequestFailure(
                    CustodyRequestFailure::CUSTODY_REQUEST_FAILURE_DENIED,
                ));
            }
            return Ok(CustodyDispatchOutcome::Receipt(receipt_of(&state)?));
        }

        let grant = match self.admission.authorize(&context).await {
            Ok(grant) => grant,
            Err(_) => {
                return Ok(CustodyDispatchOutcome::RequestFailure(
                    CustodyRequestFailure::CUSTODY_REQUEST_FAILURE_DENIED,
                ));
            }
        };

        let claim = ClaimCustodyOperation {
            stream_id: stream_id.clone(),
            operation: context.operation.clone(),
            correlation_id: context.correlation_id.clone(),
        };
        if CommandExecution::new(&self.store, &claim).execute().await.is_err() {
            return match self.load(&stream_id).await? {
                Some(state) if state.operation_ref() == Some(&context.operation) => {
                    Ok(CustodyDispatchOutcome::Receipt(receipt_of(&state)?))
                }
                Some(_) => Ok(CustodyDispatchOutcome::RequestFailure(
                    CustodyRequestFailure::CUSTODY_REQUEST_FAILURE_DENIED,
                )),
                None => Err(CustodyRuntimeError::Store),
            };
        }

        let key_request = KeyPolicyRequest {
            tenant_id: context
                .operation
                .acquisition_ref
                .as_option()
                .and_then(|reference| reference.tenant_id.as_option())
                .cloned()
                .ok_or(CustodyRuntimeError::InvalidOperation)?,
            acquisition_ref: context
                .operation
                .acquisition_ref
                .as_option()
                .cloned()
                .ok_or(CustodyRuntimeError::InvalidOperation)?,
            credential_operation_id: context
                .operation
                .credential_operation_id
                .as_option()
                .cloned()
                .ok_or(CustodyRuntimeError::InvalidOperation)?,
            credential_generation: grant.credential_generation,
            correlation_id: context.correlation_id.clone(),
        };
        match self.key_policy.recheck(key_request.clone()).await {
            Ok(KeyPolicyDecision::Eligible) => {}
            Ok(KeyPolicyDecision::Denied) => {
                return Ok(CustodyDispatchOutcome::Receipt(
                    self.fail(
                        &stream_id,
                        &context.operation,
                        AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_KEY_DENIED,
                    )
                    .await?,
                ));
            }
            Err(_) => {
                return Ok(CustodyDispatchOutcome::Receipt(
                    self.fail(
                        &stream_id,
                        &context.operation,
                        AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_CUSTODY_UNAVAILABLE,
                    )
                    .await?,
                ));
            }
        }

        let material = self
            .material
            .acquire(CustodyMaterialRequest {
                operation: context.operation.clone(),
                acceptance: grant.acceptance,
                credential_generation: grant.credential_generation,
                correlation_id: context.correlation_id.clone(),
            })
            .await;
        let outcome = match material {
            Ok(outcome) => outcome,
            Err(error) => {
                if let Some(reason) = self.material.refusal(&error) {
                    return Ok(CustodyDispatchOutcome::Receipt(
                        self.fail(&stream_id, &context.operation, reason).await?,
                    ));
                }
                self.record_unknown(&stream_id, &context.operation).await?;
                return Ok(CustodyDispatchOutcome::Receipt(self.receipt_now(&stream_id).await?));
            }
        };

        let result_key_request = KeyPolicyRequest {
            credential_generation: outcome.access_metadata.credential_generation,
            ..key_request
        };
        match self.key_policy.recheck(result_key_request).await {
            Ok(KeyPolicyDecision::Eligible) => {}
            Ok(KeyPolicyDecision::Denied) => {
                // Custody succeeded; only the release is refused. Keep the
                // custody outcome truthful and return no material.
                let succeeded = RecordCustodySucceeded {
                    stream_id: stream_id.clone(),
                    operation: context.operation.clone(),
                    access_metadata: outcome.access_metadata.clone(),
                };
                let _ = CommandExecution::new(&self.store, &succeeded).execute().await;
                return Ok(CustodyDispatchOutcome::Receipt(self.receipt_now(&stream_id).await?));
            }
            Err(_) => {
                self.record_unknown(&stream_id, &context.operation).await?;
                return Ok(CustodyDispatchOutcome::Receipt(self.receipt_now(&stream_id).await?));
            }
        }

        let succeeded = RecordCustodySucceeded {
            stream_id: stream_id.clone(),
            operation: context.operation.clone(),
            access_metadata: outcome.access_metadata.clone(),
        };
        if CommandExecution::new(&self.store, &succeeded).execute().await.is_err() {
            return Ok(CustodyDispatchOutcome::Receipt(self.receipt_now(&stream_id).await?));
        }
        Ok(CustodyDispatchOutcome::Acquired(LiveCustodyResult {
            operation: MessageField::some(context.operation),
            access_metadata: MessageField::some(outcome.access_metadata),
            credential: MessageField::some(outcome.sealed_reply),
        }))
    }

    /// Reads the authoritative receipt without material or provider I/O.
    pub async fn receipt(&self, operation: &CustodyOperationRef) -> Result<CustodyReceiptOutcome, CustodyRuntimeError> {
        let stream_id = custody_stream_id(operation).map_err(|_| CustodyRuntimeError::InvalidOperation)?;
        let Some(state) = self.load(&stream_id).await? else {
            return Ok(CustodyReceiptOutcome::Unobserved);
        };
        if state.operation_ref() != Some(operation) {
            return Ok(CustodyReceiptOutcome::RequestFailure(
                CustodyRequestFailure::CUSTODY_REQUEST_FAILURE_DENIED,
            ));
        }
        Ok(CustodyReceiptOutcome::Receipt(receipt_of(&state)?))
    }

    /// Links a refresh owned by a credential stream before relying on it.
    pub async fn link_refresh(
        &self,
        operation: &CustodyOperationRef,
        refresh: CredentialRefreshRef,
    ) -> Result<(), CustodyRuntimeError> {
        write_refresh_link(&self.store, operation, refresh).await
    }

    /// Reserves a provider exchange that can spend an assertion or rotate
    /// durable authority.
    pub async fn reserve_consumptive_exchange(
        &self,
        operation: &CustodyOperationRef,
    ) -> Result<(), CustodyRuntimeError> {
        write_exchange_reservation(&self.store, operation).await
    }

    async fn load(&self, stream_id: &str) -> Result<Option<CustodyOperationState>, CustodyRuntimeError> {
        read_custody(&self.store, stream_id).await
    }

    async fn fail(
        &self,
        stream_id: &str,
        operation: &CustodyOperationRef,
        reason: AcquisitionFailureReason,
    ) -> Result<CustodyOperationReceipt, CustodyRuntimeError> {
        let command = RecordCustodyFailed {
            stream_id: stream_id.to_owned(),
            operation: operation.clone(),
            failure: acquisition_failure(reason),
        };
        let _ = CommandExecution::new(&self.store, &command).execute().await;
        self.receipt_now(stream_id).await
    }

    async fn record_unknown(
        &self,
        stream_id: &str,
        operation: &CustodyOperationRef,
    ) -> Result<(), CustodyRuntimeError> {
        let command = RecordCustodyOutcomeUnknown {
            stream_id: stream_id.to_owned(),
            operation: operation.clone(),
        };
        let _ = CommandExecution::new(&self.store, &command).execute().await;
        Ok(())
    }

    async fn receipt_now(&self, stream_id: &str) -> Result<CustodyOperationReceipt, CustodyRuntimeError> {
        let state = self.load(stream_id).await?.ok_or(CustodyRuntimeError::Store)?;
        receipt_of(&state)
    }
}

pub(super) async fn read_custody<S: StreamRead<str>>(
    store: &S,
    stream_id: &str,
) -> Result<Option<CustodyOperationState>, CustodyRuntimeError> {
    let response = store
        .read_stream(ReadStreamRequest {
            stream_id,
            from: ReadFrom::Beginning,
        })
        .await
        .map_err(|_| CustodyRuntimeError::Store)?;
    let mut state = CustodyOperationState::default();
    let any = !response.events.is_empty();
    for event in response.events {
        match event
            .decode::<CustodyOperationEventEnvelope>()
            .map_err(|_| CustodyRuntimeError::Store)?
        {
            EventDecodeOutcome::Decoded(event) => {
                state = state.evolve(&event).map_err(|_| CustodyRuntimeError::Store)?;
            }
            EventDecodeOutcome::Skipped => return Err(CustodyRuntimeError::Store),
        }
    }
    Ok(any.then_some(state))
}

impl CustodyOperationWriter for CustodyStore {
    type Error = CustodyRuntimeError;

    async fn link_refresh(
        &self,
        operation: &CustodyOperationRef,
        refresh: CredentialRefreshRef,
    ) -> Result<(), Self::Error> {
        write_refresh_link(self, operation, refresh).await
    }

    async fn reserve_consumptive_exchange(&self, operation: &CustodyOperationRef) -> Result<(), Self::Error> {
        write_exchange_reservation(self, operation).await
    }
}

async fn write_refresh_link<S>(
    store: &S,
    operation: &CustodyOperationRef,
    refresh: CredentialRefreshRef,
) -> Result<(), CustodyRuntimeError>
where
    S: StreamRead<str> + StreamAppend<str>,
{
    let command = LinkCustodyRefresh {
        stream_id: custody_stream_id(operation).map_err(|_| CustodyRuntimeError::InvalidOperation)?,
        operation: operation.clone(),
        refresh,
    };
    CommandExecution::new(store, &command)
        .execute()
        .await
        .map_err(|_| CustodyRuntimeError::Store)?;
    Ok(())
}

async fn write_exchange_reservation<S>(store: &S, operation: &CustodyOperationRef) -> Result<(), CustodyRuntimeError>
where
    S: StreamRead<str> + StreamAppend<str>,
{
    let command = ReserveConsumptiveExchange {
        stream_id: custody_stream_id(operation).map_err(|_| CustodyRuntimeError::InvalidOperation)?,
        operation: operation.clone(),
    };
    CommandExecution::new(store, &command)
        .execute()
        .await
        .map_err(|_| CustodyRuntimeError::Store)?;
    Ok(())
}

impl<S, A, M, K> CustodyOperationWriter for CustodyRuntime<S, A, M, K>
where
    S: StreamRead<str> + StreamAppend<str>,
    A: CustodyAdmission,
    M: CustodyMaterial,
    K: KeyPolicy,
{
    type Error = CustodyRuntimeError;

    async fn link_refresh(
        &self,
        operation: &CustodyOperationRef,
        refresh: CredentialRefreshRef,
    ) -> Result<(), Self::Error> {
        CustodyRuntime::link_refresh(self, operation, refresh).await
    }

    async fn reserve_consumptive_exchange(&self, operation: &CustodyOperationRef) -> Result<(), Self::Error> {
        CustodyRuntime::reserve_consumptive_exchange(self, operation).await
    }
}

fn receipt_of(state: &CustodyOperationState) -> Result<CustodyOperationReceipt, CustodyRuntimeError> {
    state.receipt().ok_or(CustodyRuntimeError::Store)
}

/// Why the custody runtime could not answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CustodyRuntimeError {
    #[error("the custody operation reference is incomplete")]
    InvalidOperation,
    #[error("the custody operation store is unavailable or corrupt")]
    Store,
}

#[cfg(test)]
mod tests;
