//! Adapter from the broker runtime to the Core NATS transport.
//!
//! The transport supplies the authenticated route caller, the decoded request
//! and its original bytes, plus the one-shot reply publisher. The adapter maps
//! transport publication outcomes onto the broker's publication contract.

use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_std::time::EpochClock;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquisitionFailure, AcquisitionStatus, GetCredentialAcquisitionRequest,
    SealedCredentialReply,
};

use super::ports::{
    AcquisitionCustody, BrokerAdmission, KeyPolicy, OriginalReplyPublisher, ReplyPublishError, RestoreFencePort,
    TenantDirectory,
};
use super::runtime::BrokerRuntime;
use crate::ReleaseCaller;
use crate::broker_nats::{BrokerEndpoint, CredentialReplyPublishError, CredentialReplyPublisher};

/// Adapts one runtime to the transport's one-shot publisher.
pub struct TransportReplyPublisher<'a, 'b> {
    inner: &'a mut CredentialReplyPublisher<'b>,
}

impl<'a, 'b> TransportReplyPublisher<'a, 'b> {
    /// Wraps the transport publisher for one acquire call.
    pub fn new(inner: &'a mut CredentialReplyPublisher<'b>) -> Self {
        Self { inner }
    }
}

impl OriginalReplyPublisher for TransportReplyPublisher<'_, '_> {
    async fn publish(&mut self, credential: SealedCredentialReply) -> Result<(), ReplyPublishError> {
        match self.inner.publish(credential).await {
            Ok(()) => Ok(()),
            Err(CredentialReplyPublishError::InvalidCredential) => Err(
                ReplyPublishError::NotSent(
                    trogonai_credential_broker_proto::v1alpha1::ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_RESULT_UNAVAILABLE,
                ),
            ),
            Err(CredentialReplyPublishError::AlreadyAttempted) => Err(
                ReplyPublishError::NotSent(
                    trogonai_credential_broker_proto::v1alpha1::ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_TRANSPORT_NOT_SENT,
                ),
            ),
            Err(CredentialReplyPublishError::OutcomeUnknown) => Err(ReplyPublishError::OutcomeUnknown),
        }
    }
}

impl<S, A, C, K, T, F, Cl> BrokerEndpoint for BrokerRuntime<S, A, C, K, T, F, Cl>
where
    S: StreamRead<str> + StreamAppend<str> + Send + Sync + 'static,
    A: BrokerAdmission + Send + Sync + 'static,
    A::Lease: Send + Sync + 'static,
    C: AcquisitionCustody + Send + Sync + 'static,
    K: KeyPolicy + Send + Sync + 'static,
    T: TenantDirectory + Send + Sync + 'static,
    F: RestoreFencePort + Send + Sync + 'static,
    Cl: EpochClock,
{
    async fn acquire(
        &self,
        caller: &ReleaseCaller,
        request: AcquireCredentialRequest,
        original_payload: &[u8],
        reply: &mut CredentialReplyPublisher<'_>,
    ) -> Result<AcquisitionStatus, AcquisitionFailure> {
        let mut publisher = TransportReplyPublisher::new(reply);
        BrokerRuntime::acquire(self, caller, request, original_payload, &mut publisher).await
    }

    async fn get(
        &self,
        caller: &ReleaseCaller,
        request: GetCredentialAcquisitionRequest,
    ) -> Result<AcquisitionStatus, AcquisitionFailure> {
        BrokerRuntime::get(self, caller, request).await
    }
}
