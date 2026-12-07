use trogonai_proto::connections::audit::v1alpha1::GrantedUse;
use trogonai_proto::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantRef, InvocationId, ProxyBinding,
};
use trogonai_proto::secrets::broker::v1alpha1::{
    AcquireCredentialRequest, AcquisitionPurpose, ConnectorCredentialUse, connector_credential_use,
};
use trogonai_proto::secrets::exchange::v1alpha1::McpGrantRef;

/// The durable audit acknowledgement for one accepted invocation.
///
/// The audit writer creates this only after the acceptance fact is
/// acknowledged. It is evidence for the executor's own fail-closed gate; the
/// broker independently reloads and verifies the authoritative fact.
#[derive(Clone, Debug, PartialEq)]
pub struct AcceptanceAcknowledgement {
    event_id: String,
    stream: String,
    sequence: u64,
    invocation_id: InvocationId,
    correlation_id: AuditCorrelationId,
}

impl AcceptanceAcknowledgement {
    pub fn from_durable_ack(
        event_id: impl Into<String>,
        stream: impl Into<String>,
        sequence: u64,
        invocation_id: InvocationId,
        correlation_id: AuditCorrelationId,
    ) -> Result<Self, AdmissionError> {
        let event_id = event_id.into();
        let stream = stream.into();
        if event_id.is_empty() {
            return Err(AdmissionError::MissingAcceptance);
        }
        if stream.is_empty() {
            return Err(AdmissionError::MissingAcceptance);
        }
        if sequence == 0 {
            return Err(AdmissionError::MissingAcceptance);
        }
        if invocation_id.value.is_empty() || correlation_id.value.is_empty() {
            return Err(AdmissionError::MissingAcceptance);
        }
        Ok(Self {
            event_id,
            stream,
            sequence,
            invocation_id,
            correlation_id,
        })
    }

    pub fn event_id(&self) -> &str {
        &self.event_id
    }

    pub fn stream(&self) -> &str {
        &self.stream
    }

    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    pub const fn correlation_id(&self) -> &AuditCorrelationId {
        &self.correlation_id
    }
}

/// One invocation whose acceptance has been acknowledged and whose grant
/// binding is fixed. It can only produce the typed broker request; it cannot
/// select a secret, key, host, scope, or reply key.
#[derive(Clone, Debug)]
pub struct AdmittedInvocation {
    granted_use: GrantedUse,
    credential_use: ConnectorCredentialUse,
    invocation_id: InvocationId,
    correlation_id: AuditCorrelationId,
    purpose: AcquisitionPurpose,
    acceptance: AcceptanceAcknowledgement,
}

impl AdmittedInvocation {
    pub fn from_acknowledged(
        granted_use: GrantedUse,
        credential_use: ConnectorCredentialUse,
        invocation_id: InvocationId,
        correlation_id: AuditCorrelationId,
        purpose: AcquisitionPurpose,
        acceptance: AcceptanceAcknowledgement,
    ) -> Result<Self, AdmissionError> {
        if invocation_id.value.is_empty() {
            return Err(AdmissionError::MissingInvocation);
        }
        if correlation_id.value.is_empty() {
            return Err(AdmissionError::MissingCorrelation);
        }
        if !granted_use.session_id.is_set() {
            return Err(AdmissionError::MissingSession);
        }
        if granted_use.execution_attempt_id.is_empty() {
            return Err(AdmissionError::MissingAttempt);
        }
        if !granted_use.plan_digest.is_set() {
            return Err(AdmissionError::MissingPlan);
        }
        if acceptance.invocation_id != invocation_id || acceptance.correlation_id != correlation_id {
            return Err(AdmissionError::AcceptanceMismatch);
        }
        let invocation = Self {
            granted_use,
            credential_use,
            invocation_id,
            correlation_id,
            purpose,
            acceptance,
        };
        invocation.require_grant_match()?;
        Ok(invocation)
    }

    pub const fn acceptance(&self) -> &AcceptanceAcknowledgement {
        &self.acceptance
    }

    pub const fn granted_use(&self) -> &GrantedUse {
        &self.granted_use
    }

    pub const fn purpose(&self) -> &AcquisitionPurpose {
        &self.purpose
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    pub const fn correlation_id(&self) -> &AuditCorrelationId {
        &self.correlation_id
    }

    pub const fn credential_use(&self) -> &ConnectorCredentialUse {
        &self.credential_use
    }

    pub fn to_request(&self) -> AcquireCredentialRequest {
        AcquireCredentialRequest {
            r#use: self.credential_use.clone().into(),
            invocation_id: self.invocation_id.clone().into(),
            correlation_id: self.correlation_id.clone().into(),
            purpose: self.purpose.clone().into(),
        }
    }

    pub fn require_http_binding(
        &self,
        binding: &ProxyBinding,
        grant: &ConnectionGrantRef,
    ) -> Result<(), AdmissionError> {
        let Some(connector_credential_use::Binding::HttpProxy(use_ref)) = self.credential_use.binding.as_ref() else {
            return Err(AdmissionError::WrongUseMode);
        };
        let use_binding = use_ref.binding_id.as_option().ok_or(AdmissionError::MissingBinding)?;
        let expected_binding = binding.binding_id.as_option().ok_or(AdmissionError::MissingBinding)?;
        if use_binding != expected_binding {
            return Err(AdmissionError::BindingMismatch);
        }
        if use_ref.grant_ref.as_option() != Some(grant) {
            return Err(AdmissionError::GrantMismatch);
        }
        if !binding.credential_role.is_set() {
            return Err(AdmissionError::AnonymousBinding);
        }
        self.require_grant_match()
    }

    pub fn require_mcp_grant(&self, grant: &McpGrantRef) -> Result<(), AdmissionError> {
        let Some(connector_credential_use::Binding::McpSession(use_grant)) = self.credential_use.binding.as_ref()
        else {
            return Err(AdmissionError::WrongUseMode);
        };
        if use_grant.as_ref() != grant {
            return Err(AdmissionError::BindingMismatch);
        }
        if !grant.credential_role.is_set() {
            return Err(AdmissionError::AnonymousBinding);
        }
        self.require_grant_match()
    }

    fn require_grant_match(&self) -> Result<(), AdmissionError> {
        let granted = self
            .granted_use
            .grant_ref
            .as_option()
            .ok_or(AdmissionError::MissingGrant)?;
        let used = match self.credential_use.binding.as_ref() {
            Some(connector_credential_use::Binding::HttpProxy(binding)) => {
                binding.grant_ref.as_option().ok_or(AdmissionError::MissingGrant)?
            }
            Some(connector_credential_use::Binding::McpSession(grant)) => {
                grant.grant_ref.as_option().ok_or(AdmissionError::MissingGrant)?
            }
            None => return Err(AdmissionError::MissingUse),
        };
        if granted != used {
            return Err(AdmissionError::GrantMismatch);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AdmissionError {
    #[error("admitted Session use is missing its Session")]
    MissingSession,
    #[error("admitted Session use is missing its execution attempt")]
    MissingAttempt,
    #[error("admitted Session use is missing its plan digest")]
    MissingPlan,
    #[error("credential use is missing")]
    MissingUse,
    #[error("credential use names a different grant than the admitted Session or executor")]
    GrantMismatch,
    #[error("grant reference is missing")]
    MissingGrant,
    #[error("binding reference is missing")]
    MissingBinding,
    #[error("credential use is for a different binding")]
    BindingMismatch,
    #[error("invocation id is missing")]
    MissingInvocation,
    #[error("audit correlation id is missing")]
    MissingCorrelation,
    #[error("durable acceptance acknowledgement is missing")]
    MissingAcceptance,
    #[error("durable acceptance acknowledgement is for another invocation")]
    AcceptanceMismatch,
    #[error("the binding is anonymous and must not acquire a credential")]
    AnonymousBinding,
    #[error("the invocation is not for this executor's use mode")]
    WrongUseMode,
}
