use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogonai_credential_broker_proto::custody::v1alpha1::{CustodyOperationRef, CustodyRequestFailure};
use trogonai_credential_broker_proto::state::v1alpha1::acquisition::Phase;

use super::acquisition::read_acquisition;
use super::custody_runtime::{CustodyRuntime, CustodyRuntimeError};
use super::ports::{
    AcquisitionCustody, CustodyAdmission, CustodyCallContext, CustodyDispatchOutcome, CustodyMaterial,
    CustodyReceiptOutcome, KeyPolicy,
};
use super::runtime::LiveCustodyDispatch;
use super::store::acquisition_stream_id;

/// Connects the broker to in-process custody. The audit correlation comes
/// from the exact committed acquisition history.
pub struct CommittedCustody<S, C> {
    acquisitions: S,
    custody: C,
}

impl<S, C> CommittedCustody<S, C> {
    /// Takes the authoritative acquisition store and its paired custody runtime.
    pub fn new(acquisitions: S, custody: C) -> Self {
        Self { acquisitions, custody }
    }
}

impl<S, T, A, M, K> AcquisitionCustody for CommittedCustody<S, CustodyRuntime<T, A, M, K>>
where
    S: StreamRead<str> + Send + Sync,
    T: StreamRead<str> + StreamAppend<str> + Send + Sync,
    A: CustodyAdmission,
    M: CustodyMaterial,
    K: KeyPolicy,
{
    type Error = CustodyRuntimeError;

    async fn dispatch(&self, dispatch: LiveCustodyDispatch<'_>) -> Result<CustodyDispatchOutcome, Self::Error> {
        let operation = dispatch.operation();
        let denied = CustodyDispatchOutcome::RequestFailure(CustodyRequestFailure::Denied);
        let (Some(reference), Some(operation_id)) = (
            operation.acquisition_ref.as_option(),
            operation.credential_operation_id.as_option(),
        ) else {
            return Ok(denied);
        };
        let stream_id = acquisition_stream_id(reference).map_err(|_| CustodyRuntimeError::InvalidOperation)?;
        let Some(state) = read_acquisition(&self.acquisitions, &stream_id)
            .await
            .map_err(|_| CustodyRuntimeError::Store)?
        else {
            return Ok(denied);
        };
        let Some(acquisition) = state.present() else {
            return Ok(denied);
        };
        if acquisition.acquisition_ref.as_option() != Some(reference)
            || !matches!(acquisition.phase.as_ref(), Some(Phase::Dispatched(id)) if id.as_ref() == operation_id)
        {
            return Ok(denied);
        }
        let Some(correlation_id) = acquisition
            .acceptance
            .as_option()
            .and_then(|acceptance| acceptance.correlation_id.as_option())
        else {
            return Ok(denied);
        };
        self.custody
            .dispatch(CustodyCallContext {
                operation: operation.clone(),
                correlation_id: correlation_id.clone(),
            })
            .await
    }

    async fn receipt(&self, operation: &CustodyOperationRef) -> Result<CustodyReceiptOutcome, Self::Error> {
        self.custody.receipt(operation).await
    }
}
