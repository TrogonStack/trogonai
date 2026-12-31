use buffa::MessageField;
use trogon_connection_audit::relay_journal::RelayAuditAcknowledgement;
use trogonai_connection_audit_proto::audit::v1alpha1::{
    GrantedUse, ModelInferenceUse, WorkloadUse as AuditWorkloadUse,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProviderAccountRef;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantRef, InvocationId, ProxyBinding,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquisitionPurpose, ConnectorCredentialUse, connector_credential_use,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;
use trogonai_secrets_exchange_proto::v1alpha1::McpGrantRef;

#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadUse {
    pub grant_ref: ConnectionGrantRef,
    pub principal: WorkloadPrincipal,
    pub purpose: WorkloadPurpose,
    pub file_import_id: Option<FileImportId>,
    pub provider_account: Option<ProviderAccountRef>,
}

impl WorkloadUse {
    #[must_use]
    pub(super) fn model_audit(&self) -> Option<ModelInferenceUse> {
        (self.purpose == WorkloadPurpose::ModelInference
            && self.file_import_id.is_none()
            && self.provider_account.is_none())
        .then(|| ModelInferenceUse {
            grant_ref: MessageField::some(self.grant_ref.clone()),
            principal: MessageField::some(self.principal.clone()),
            purpose: self.purpose.into(),
        })
    }

    #[must_use]
    pub(super) fn files_audit(&self) -> AuditWorkloadUse {
        AuditWorkloadUse {
            grant_ref: MessageField::some(self.grant_ref.clone()),
            principal: MessageField::some(self.principal.clone()),
            purpose: self.purpose.into(),
            file_import_id: self
                .file_import_id
                .clone()
                .map_or_else(MessageField::none, MessageField::some),
            provider_account: match self.provider_account.clone() {
                Some(provider_account) => MessageField::some(provider_account),
                None => MessageField::none(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum AuthorizedUse {
    Session(GrantedUse),
    Workload(WorkloadUse),
}

impl AuthorizedUse {
    pub(super) const fn granted_use(&self) -> Option<&GrantedUse> {
        match self {
            Self::Session(granted) => Some(granted),
            Self::Workload(_) => None,
        }
    }

    pub(super) const fn workload_use(&self) -> Option<&WorkloadUse> {
        match self {
            Self::Workload(workload) => Some(workload),
            Self::Session(_) => None,
        }
    }

    #[must_use]
    pub fn grant_ref(&self) -> Option<&ConnectionGrantRef> {
        match self {
            Self::Session(granted) => granted.grant_ref.as_option(),
            Self::Workload(workload) => Some(&workload.grant_ref),
        }
    }
}

impl From<GrantedUse> for AuthorizedUse {
    fn from(granted: GrantedUse) -> Self {
        Self::Session(granted)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AcceptanceAcknowledgement(RelayAuditAcknowledgement);

impl AcceptanceAcknowledgement {
    pub fn from_durable_ack(
        event_id: impl Into<String>,
        stream: impl Into<String>,
        sequence: u64,
        invocation_id: InvocationId,
        correlation_id: AuditCorrelationId,
    ) -> Result<Self, AdmissionError> {
        RelayAuditAcknowledgement::from_durable_ack(event_id, stream, sequence, invocation_id, correlation_id)
            .map(Self)
            .ok_or(AdmissionError::MissingAcceptance)
    }

    pub fn event_id(&self) -> &str {
        self.0.event_id()
    }

    pub fn stream(&self) -> &str {
        self.0.stream()
    }

    pub const fn sequence(&self) -> u64 {
        self.0.sequence()
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        self.0.invocation_id()
    }

    pub const fn correlation_id(&self) -> &AuditCorrelationId {
        self.0.correlation_id()
    }
}

impl From<AcceptanceAcknowledgement> for RelayAuditAcknowledgement {
    fn from(acknowledgement: AcceptanceAcknowledgement) -> Self {
        acknowledgement.0
    }
}

/// One invocation whose acceptance has been acknowledged and whose grant
/// binding is fixed. It can only produce the typed broker request; it cannot
/// select a secret, key, host, scope, or reply key.
#[derive(Clone, Debug)]
pub struct AdmittedInvocation {
    authorized_use: AuthorizedUse,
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
        Self::from_authorized(
            AuthorizedUse::Session(granted_use),
            credential_use,
            invocation_id,
            correlation_id,
            purpose,
            acceptance,
        )
    }

    pub fn from_authorized(
        authorized_use: AuthorizedUse,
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
        match &authorized_use {
            AuthorizedUse::Session(granted) => {
                if !granted.session_id.is_set() {
                    return Err(AdmissionError::MissingSession);
                }
                if granted.execution_attempt_id.is_empty() {
                    return Err(AdmissionError::MissingAttempt);
                }
                if !granted.plan_digest.is_set() {
                    return Err(AdmissionError::MissingPlan);
                }
            }
            AuthorizedUse::Workload(workload) => {
                if workload.principal.spiffe_id.is_empty()
                    || workload.principal.tenant.is_empty()
                    || workload.principal.project.is_empty()
                    || workload.principal.application_id.is_some()
                {
                    return Err(AdmissionError::MissingUse);
                }
                match (workload.principal.role.as_known(), workload.purpose) {
                    (Some(WorkloadRole::Files), WorkloadPurpose::FileImport) => {
                        if workload.file_import_id.as_ref().is_none_or(|id| id.value.is_empty()) {
                            return Err(AdmissionError::MissingFileImport);
                        }
                    }
                    (Some(WorkloadRole::LlmGateway), WorkloadPurpose::ModelInference)
                        if workload.file_import_id.is_none() && workload.provider_account.is_none() => {}
                    _ => return Err(AdmissionError::MissingUse),
                }
            }
        }
        if acceptance.invocation_id() != &invocation_id || acceptance.correlation_id() != &correlation_id {
            return Err(AdmissionError::AcceptanceMismatch);
        }
        let invocation = Self {
            authorized_use,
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

    #[must_use]
    pub const fn granted_use(&self) -> Option<&GrantedUse> {
        self.authorized_use.granted_use()
    }

    #[must_use]
    pub const fn workload_use(&self) -> Option<&WorkloadUse> {
        self.authorized_use.workload_use()
    }

    #[must_use]
    pub const fn authorized_use(&self) -> &AuthorizedUse {
        &self.authorized_use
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
        if !binding.credential_role.is_set() && !matches!(self.authorized_use, AuthorizedUse::Workload(_)) {
            return Err(AdmissionError::MissingCredentialRole);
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
            return Err(AdmissionError::MissingCredentialRole);
        }
        self.require_grant_match()
    }

    fn require_grant_match(&self) -> Result<(), AdmissionError> {
        let granted = self.authorized_use.grant_ref().ok_or(AdmissionError::MissingGrant)?;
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
    #[error("the binding has no credential role for acquiring a provider credential")]
    MissingCredentialRole,
    #[error("admitted workload use is missing its file import")]
    MissingFileImport,
    #[error("the invocation is not for this executor's use mode")]
    WrongUseMode,
}
