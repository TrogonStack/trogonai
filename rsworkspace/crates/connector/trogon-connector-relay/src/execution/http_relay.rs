use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{ConnectionGrantRef, ProxyBinding};

use super::{AcquisitionPort, AdmissionError, AdmittedInvocation, BrokerOnlyAcquisition, BrokerOnlyAcquisitionError};
use crate::acquisition::VerifiedCredential;

/// The trusted HTTP relay call site for one immutable proxy binding.
pub struct HttpRelayExecutor<P> {
    acquisition: BrokerOnlyAcquisition<P>,
    binding: ProxyBinding,
    grant: ConnectionGrantRef,
}

impl<P> HttpRelayExecutor<P>
where
    P: AcquisitionPort,
{
    pub fn new(
        acquisition: BrokerOnlyAcquisition<P>,
        binding: ProxyBinding,
        grant: ConnectionGrantRef,
    ) -> Result<Self, AdmissionError> {
        if binding.binding_id.as_option().is_none_or(|id| id.value.is_empty()) {
            return Err(AdmissionError::MissingBinding);
        }
        if binding
            .credential_role
            .as_option()
            .is_none_or(|role| role.value.is_empty())
        {
            return Err(AdmissionError::MissingCredentialRole);
        }
        if grant.grant_id.as_option().is_none_or(|id| id.value.is_empty())
            || grant
                .resource_parent
                .as_option()
                .and_then(|parent| parent.project_id.as_option())
                .is_none_or(|project| project.value.is_empty())
        {
            return Err(AdmissionError::MissingGrant);
        }
        Ok(Self {
            acquisition,
            binding,
            grant,
        })
    }

    pub const fn binding(&self) -> &ProxyBinding {
        &self.binding
    }

    /// Acquire the credential for an invocation admitted to this binding.
    ///
    /// A binding id, grant id, or acceptance acknowledgement from another
    /// binding is refused before any broker call.
    pub async fn acquire_for(
        &self,
        invocation: &AdmittedInvocation,
    ) -> Result<VerifiedCredential, HttpRelayExecutionError<P::Error>> {
        invocation.require_http_binding(&self.binding, &self.grant)?;
        Ok(self.acquisition.acquire(invocation).await?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HttpRelayExecutionError<E>
where
    E: std::error::Error + 'static,
{
    #[error("invocation does not match the relay binding")]
    Admission(#[from] AdmissionError),
    #[error("broker-only acquisition failed")]
    Acquisition(#[from] BrokerOnlyAcquisitionError<E>),
}
