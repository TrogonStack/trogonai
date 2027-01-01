use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::{
    ConnectionAuditFact, ModelInferenceUse, WorkloadUse, connection_audit_fact,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptRef, ConnectionGrantRef, ConnectionRef, ConnectionUseMode, InvocationId,
    provider_account_ref,
};
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicyRuleKind, policy_subject};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;

mod constants;

pub use constants::AUDIT_EVENT_NAMESPACE;

/// Which fact of an invocation a deterministic id names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuditEventKind {
    Acceptance,
    Completion,
}

impl AuditEventKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Acceptance => "acceptance",
            Self::Completion => "completion",
        }
    }
}

/// The authorization arm that an audit fact must carry.
#[derive(Clone, Debug, PartialEq)]
pub enum AuditAuthorization {
    Granted(ConnectionGrantRef),
    Workload(WorkloadUse),
    ModelInference(ModelInferenceUse),
    IdentityProbe(AuthorizationAttemptRef),
}

impl AuditAuthorization {
    pub fn grant_ref(&self) -> Option<&ConnectionGrantRef> {
        match self {
            Self::Granted(grant) => Some(grant),
            Self::Workload(workload) => workload.grant_ref.as_option(),
            Self::ModelInference(model) => model.grant_ref.as_option(),
            Self::IdentityProbe(_) => None,
        }
    }

    pub fn attempt_ref(&self) -> Option<&AuthorizationAttemptRef> {
        match self {
            Self::IdentityProbe(attempt) => Some(attempt),
            Self::Granted(_) | Self::Workload(_) | Self::ModelInference(_) => None,
        }
    }
}

/// Every identity that must agree before a fact is authoritative.
///
/// `correlation_id` is carried into the acknowledgement so the custody record
/// and the provider-facing record can be joined. The fact itself has no
/// correlation field, so the reader reports that binding as caller-supplied
/// unless a separate reviewed owner record proves it.
#[derive(Clone, Debug, PartialEq)]
pub struct AuditFactKey {
    tenant: NodeId,
    connection: ConnectionRef,
    invocation: InvocationId,
    authorization: AuditAuthorization,
    correlation: AuditCorrelationId,
}

impl AuditFactKey {
    pub fn granted(
        tenant: NodeId,
        connection: ConnectionRef,
        invocation: InvocationId,
        grant_ref: ConnectionGrantRef,
        correlation: AuditCorrelationId,
    ) -> Result<Self, AuditFactKeyError> {
        let key = Self {
            tenant,
            connection,
            invocation,
            authorization: AuditAuthorization::Granted(grant_ref),
            correlation,
        };
        key.validate()?;
        Ok(key)
    }

    pub fn identity_probe(
        tenant: NodeId,
        connection: ConnectionRef,
        invocation: InvocationId,
        attempt_ref: AuthorizationAttemptRef,
        correlation: AuditCorrelationId,
    ) -> Result<Self, AuditFactKeyError> {
        let key = Self {
            tenant,
            connection,
            invocation,
            authorization: AuditAuthorization::IdentityProbe(attempt_ref),
            correlation,
        };
        key.validate()?;
        Ok(key)
    }

    pub fn workload(
        tenant: NodeId,
        connection: ConnectionRef,
        invocation: InvocationId,
        workload: WorkloadUse,
        correlation: AuditCorrelationId,
    ) -> Result<Self, AuditFactKeyError> {
        let key = Self {
            tenant,
            connection,
            invocation,
            authorization: AuditAuthorization::Workload(workload),
            correlation,
        };
        key.validate()?;
        Ok(key)
    }

    pub fn model_inference(
        tenant: NodeId,
        connection: ConnectionRef,
        invocation: InvocationId,
        model_inference: ModelInferenceUse,
        correlation: AuditCorrelationId,
    ) -> Result<Self, AuditFactKeyError> {
        let key = Self {
            tenant,
            connection,
            invocation,
            authorization: AuditAuthorization::ModelInference(model_inference),
            correlation,
        };
        key.validate()?;
        Ok(key)
    }

    pub fn validate(&self) -> Result<(), AuditFactKeyError> {
        if self.tenant.value.is_empty() {
            return Err(AuditFactKeyError::MissingTenant);
        }
        if self.invocation.value.is_empty() {
            return Err(AuditFactKeyError::MissingInvocation);
        }
        validate_correlation(&self.correlation)?;
        let connection_id_present = self
            .connection
            .connection_id
            .as_option()
            .is_some_and(|id| !id.value.is_empty());
        if !connection_id_present {
            return Err(AuditFactKeyError::MissingConnection);
        }
        let digest = self
            .connection
            .configuration_digest
            .as_option()
            .ok_or(AuditFactKeyError::MissingConnection)?;
        if digest.algorithm != "sha256" || digest.value.len() != 32 {
            return Err(AuditFactKeyError::MissingConnection);
        }
        let release = self
            .connection
            .connector_release_ref
            .as_option()
            .ok_or(AuditFactKeyError::MissingConnection)?;
        if release.release_id.as_option().is_none_or(|id| id.value.is_empty())
            || release
                .definition_digest
                .as_option()
                .is_none_or(|digest| digest.algorithm != "sha256" || digest.value.len() != 32)
            || release
                .resource_parent
                .as_option()
                .and_then(|parent| parent.connector_id.as_option())
                .is_none_or(|id| id.value.is_empty())
        {
            return Err(AuditFactKeyError::MissingConnection);
        }
        let connection_parent = self
            .connection
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .filter(|project| !project.value.is_empty())
            .ok_or(AuditFactKeyError::MissingConnection)?;
        match &self.authorization {
            AuditAuthorization::Granted(grant) => validate_grant_ref(grant)?,
            AuditAuthorization::Workload(workload) => {
                validate_grant_ref(workload.grant_ref.as_option().ok_or(AuditFactKeyError::MissingGrant)?)?;
                validate_workload_use(workload, &self.tenant)?;
            }
            AuditAuthorization::ModelInference(model) => {
                validate_grant_ref(model.grant_ref.as_option().ok_or(AuditFactKeyError::MissingGrant)?)?;
                let principal = model
                    .principal
                    .as_option()
                    .ok_or(AuditFactKeyError::FactAuthorizationMismatch)?;
                if model.purpose.as_known() != Some(WorkloadPurpose::ModelInference)
                    || principal.role.as_known() != Some(WorkloadRole::LlmGateway)
                    || principal.spiffe_id.is_empty()
                    || principal.tenant != self.tenant.value
                    || principal.application_id.is_some()
                    || principal.project != connection_parent.value
                    || model.grant_ref.resource_parent != self.connection.resource_parent
                {
                    return Err(AuditFactKeyError::FactAuthorizationMismatch);
                }
            }
            AuditAuthorization::IdentityProbe(attempt) => {
                if attempt.attempt_id.as_option().is_none_or(|id| id.value.is_empty()) {
                    return Err(AuditFactKeyError::MissingAttempt);
                }
                let attempt_parent = attempt
                    .resource_parent
                    .as_option()
                    .and_then(|parent| parent.project_id.as_option())
                    .filter(|project| !project.value.is_empty())
                    .ok_or(AuditFactKeyError::MissingAttempt)?;
                if attempt_parent != connection_parent {
                    return Err(AuditFactKeyError::AttemptParentMismatch);
                }
            }
        }
        Ok(())
    }

    pub const fn tenant(&self) -> &NodeId {
        &self.tenant
    }

    pub const fn connection(&self) -> &ConnectionRef {
        &self.connection
    }

    pub const fn invocation(&self) -> &InvocationId {
        &self.invocation
    }

    pub const fn authorization(&self) -> &AuditAuthorization {
        &self.authorization
    }

    pub fn grant_ref(&self) -> Option<&ConnectionGrantRef> {
        self.authorization.grant_ref()
    }

    pub fn attempt_ref(&self) -> Option<&AuthorizationAttemptRef> {
        self.authorization.attempt_ref()
    }

    pub const fn correlation(&self) -> &AuditCorrelationId {
        &self.correlation
    }

    /// Exact subject for the invocation's facts.
    ///
    /// The Connection is the stream key. Tenant and invocation are additional
    /// subject tokens so a reader can prove tenant isolation and perform an
    /// exact lookup without scanning another tenant's history. Every token is
    /// lowercase hex, so the subject is injective and safe for arbitrary ids.
    pub fn subject(&self) -> Result<String, AuditFactKeyError> {
        self.validate()?;
        Ok(format!(
            "{}.{}.{}.{}.{}",
            super::CONNECTION_AUDIT_SUBJECT_PREFIX,
            hex::encode(self.tenant.value.as_bytes()),
            hex::encode(
                self.connection
                    .resource_parent
                    .as_option()
                    .and_then(|parent| parent.project_id.as_option())
                    .map(|project| project.value.as_str())
                    .unwrap_or_default()
                    .as_bytes()
            ),
            hex::encode(
                self.connection
                    .connection_id
                    .as_option()
                    .map(|id| id.value.as_str())
                    .unwrap_or_default()
                    .as_bytes()
            ),
            hex::encode(self.invocation.value.as_bytes()),
        ))
    }

    /// Subject filter for a caller that has tenant and invocation but not the
    /// Connection. The reader still verifies the exact subject of every
    /// returned fact, so this is not a cross-tenant read.
    pub fn tenant_invocation_filter(tenant: &NodeId, invocation: &InvocationId) -> Result<String, AuditFactKeyError> {
        if tenant.value.is_empty() {
            return Err(AuditFactKeyError::MissingTenant);
        }
        if invocation.value.is_empty() {
            return Err(AuditFactKeyError::MissingInvocation);
        }
        Ok(format!(
            "{}.{}.*.*.{}",
            super::CONNECTION_AUDIT_SUBJECT_PREFIX,
            hex::encode(tenant.value.as_bytes()),
            hex::encode(invocation.value.as_bytes()),
        ))
    }

    /// Verifies that a fact carries this exact tenant, Connection, invocation
    /// and authorization arm. Correlation is not present in the fact.
    pub fn validate_fact(&self, fact: &ConnectionAuditFact) -> Result<(), AuditFactKeyError> {
        self.validate()?;
        if fact.tenant.as_option() != Some(&self.tenant)
            || fact.invocation_id.as_option() != Some(&self.invocation)
            || fact.connection_ref.as_option() != Some(&self.connection)
        {
            return Err(AuditFactKeyError::FactIdentityMismatch);
        }
        match (&self.authorization, fact.authorization.as_ref()) {
            (AuditAuthorization::Granted(expected), Some(connection_audit_fact::Authorization::Granted(actual))) => {
                if actual.grant_ref.as_option() != Some(expected) {
                    return Err(AuditFactKeyError::FactAuthorizationMismatch);
                }
                if fact.mode.as_ref().and_then(|mode| mode.as_known()).is_none()
                    || fact.authorization_generation.unwrap_or(0) == 0
                {
                    return Err(AuditFactKeyError::FactAuthorizationMismatch);
                }
            }
            (AuditAuthorization::Workload(expected), Some(connection_audit_fact::Authorization::Workload(actual)))
                if actual.as_ref() == expected =>
            {
                validate_workload_fact(fact, &actual.principal)?;
            }
            (
                AuditAuthorization::ModelInference(expected),
                Some(connection_audit_fact::Authorization::ModelInference(actual)),
            ) if actual.as_ref() == expected => {
                validate_workload_fact(fact, &actual.principal)?;
            }
            (
                AuditAuthorization::IdentityProbe(expected),
                Some(connection_audit_fact::Authorization::IdentityProbe(actual)),
            ) => {
                if actual.as_ref() != expected {
                    return Err(AuditFactKeyError::FactAuthorizationMismatch);
                }
                if fact.mode.is_some()
                    || fact.authorization_generation.is_some()
                    || fact.permit_ref.is_set()
                    || fact.delegation.is_set()
                    || fact.proxy_binding_id.is_set()
                    || fact.mcp_tool.is_set()
                {
                    return Err(AuditFactKeyError::IdentityProbeHasGrantFields);
                }
            }
            _ => return Err(AuditFactKeyError::FactAuthorizationMismatch),
        }
        Ok(())
    }
}

fn validate_workload_fact(
    fact: &ConnectionAuditFact,
    workload: &trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadPrincipal,
) -> Result<(), AuditFactKeyError> {
    let principal = fact
        .principal
        .as_option()
        .ok_or(AuditFactKeyError::FactAuthorizationMismatch)?;
    if principal.value.as_str() != workload.spiffe_id.as_str() {
        return Err(AuditFactKeyError::FactAuthorizationMismatch);
    }
    if let Some(permit_subject) = fact
        .permit_ref
        .as_option()
        .and_then(|permit| permit.subject.as_option())
        .and_then(|subject| subject.subject.as_ref())
        && !matches!(
            permit_subject,
            policy_subject::Subject::Workload(role)
                if *role == workload.role
        )
    {
        return Err(AuditFactKeyError::FactAuthorizationMismatch);
    }
    if workload.role.as_known() == Some(WorkloadRole::LlmGateway)
        && !matches!(fact.fact, Some(connection_audit_fact::Fact::Denied(_)))
    {
        let permit = fact
            .permit_ref
            .as_option()
            .ok_or(AuditFactKeyError::FactAuthorizationMismatch)?;
        let delegation = fact
            .delegation
            .as_option()
            .ok_or(AuditFactKeyError::FactAuthorizationMismatch)?;
        if permit.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission)
            || permit.stream_revision == 0
            || permit.subject.subject.is_none()
            || delegation.owner.value.is_empty()
            || delegation.delegating_permit_ref.as_option() != Some(permit)
        {
            return Err(AuditFactKeyError::FactAuthorizationMismatch);
        }
    }
    if fact.mode != Some(ConnectionUseMode::HttpProxy.into())
        || fact.proxy_binding_id.as_option().is_none_or(|id| {
            !(1..=128).contains(&id.value.len())
                || !id
                    .value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
        || fact.mcp_binding_id.is_set()
        || fact.mcp_tool.is_set()
        || fact.authorization_generation.unwrap_or(0) == 0
    {
        return Err(AuditFactKeyError::FactAuthorizationMismatch);
    }
    Ok(())
}

fn validate_workload_use(workload: &WorkloadUse, tenant: &NodeId) -> Result<(), AuditFactKeyError> {
    let principal = workload
        .principal
        .as_option()
        .ok_or(AuditFactKeyError::FactAuthorizationMismatch)?;
    if principal.spiffe_id.is_empty()
        || principal.tenant.is_empty()
        || principal.project.is_empty()
        || principal.tenant != tenant.value
        || principal.application_id.is_some()
    {
        return Err(AuditFactKeyError::FactAuthorizationMismatch);
    }
    match (principal.role.as_known(), workload.purpose.as_known()) {
        (Some(WorkloadRole::Files), Some(WorkloadPurpose::FileImport))
            if workload
                .file_import_id
                .as_option()
                .is_some_and(|id| !id.value.is_empty()) => {}
        _ => return Err(AuditFactKeyError::FactAuthorizationMismatch),
    }
    if let Some(account) = workload.provider_account.as_option() {
        let valid = match account.account.as_ref() {
            Some(provider_account_ref::Account::SlackTeamId(team)) => !team.is_empty(),
            Some(provider_account_ref::Account::GithubInstallationId(installation)) => *installation > 0,
            None => false,
        };
        if !valid {
            return Err(AuditFactKeyError::FactAuthorizationMismatch);
        }
    }
    Ok(())
}

fn validate_correlation(correlation: &AuditCorrelationId) -> Result<(), AuditFactKeyError> {
    let value = correlation.value.as_str();
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/@+~[]-".contains(&byte))
    {
        return Err(AuditFactKeyError::InvalidCorrelation);
    }
    Ok(())
}

/// The relay's stable audit identity, reproduced exactly so a writer can use
/// the id the relay already records in its journal.
pub fn relay_audit_event_id(
    tenant: &str,
    grant_project: &str,
    grant_id: &str,
    invocation: &str,
    kind: AuditEventKind,
) -> Result<String, AuditFactKeyError> {
    if tenant.is_empty() || grant_project.is_empty() || grant_id.is_empty() || invocation.is_empty() {
        return Err(AuditFactKeyError::MissingGrant);
    }
    let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
    for field in [
        AUDIT_EVENT_NAMESPACE,
        tenant,
        grant_project,
        grant_id,
        invocation,
        kind.as_str(),
    ] {
        let bytes = field.as_bytes();
        sha2::Digest::update(&mut hasher, (bytes.len() as u32).to_be_bytes());
        sha2::Digest::update(&mut hasher, bytes);
    }
    Ok(format!(
        "{AUDIT_EVENT_NAMESPACE}/{}",
        hex::encode(sha2::Digest::finalize(hasher))
    ))
}

/// Builds the key from an already validated fact. The caller still supplies
/// the correlation because it is not present in the fact.
pub fn key_from_fact(
    fact: &ConnectionAuditFact,
    correlation: AuditCorrelationId,
) -> Result<AuditFactKey, AuditFactKeyError> {
    let tenant = fact
        .tenant
        .as_option()
        .cloned()
        .ok_or(AuditFactKeyError::MissingTenant)?;
    let connection = fact
        .connection_ref
        .as_option()
        .cloned()
        .ok_or(AuditFactKeyError::MissingConnection)?;
    let invocation = fact
        .invocation_id
        .as_option()
        .cloned()
        .ok_or(AuditFactKeyError::MissingInvocation)?;
    let authorization = match fact.authorization.as_ref() {
        Some(connection_audit_fact::Authorization::Granted(granted)) => granted
            .grant_ref
            .as_option()
            .cloned()
            .map(AuditAuthorization::Granted)
            .ok_or(AuditFactKeyError::MissingGrant)?,
        Some(connection_audit_fact::Authorization::ModelInference(model)) => {
            AuditAuthorization::ModelInference(model.as_ref().clone())
        }
        Some(connection_audit_fact::Authorization::Workload(workload)) => {
            AuditAuthorization::Workload(workload.as_ref().clone())
        }
        Some(connection_audit_fact::Authorization::IdentityProbe(attempt)) => {
            AuditAuthorization::IdentityProbe(attempt.as_ref().clone())
        }
        None => return Err(AuditFactKeyError::MissingAuthorization),
    };
    let key = AuditFactKey {
        tenant,
        connection,
        invocation,
        authorization,
        correlation,
    };
    key.validate_fact(fact)?;
    Ok(key)
}

fn validate_grant_ref(grant: &ConnectionGrantRef) -> Result<(), AuditFactKeyError> {
    if grant.grant_id.as_option().is_none_or(|id| id.value.is_empty()) {
        return Err(AuditFactKeyError::MissingGrant);
    }
    if grant
        .resource_parent
        .as_option()
        .and_then(|parent| parent.project_id.as_option())
        .is_none_or(|project| project.value.is_empty())
    {
        return Err(AuditFactKeyError::MissingGrant);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AuditFactKeyError {
    #[error("tenant is required")]
    MissingTenant,
    #[error("connection reference is incomplete")]
    MissingConnection,
    #[error("invocation id is required")]
    MissingInvocation,
    #[error("grant reference is incomplete")]
    MissingGrant,
    #[error("authorization attempt reference is incomplete")]
    MissingAttempt,
    #[error("the attempt and connection custody parents differ")]
    AttemptParentMismatch,
    #[error("audit correlation id is invalid")]
    InvalidCorrelation,
    #[error("the fact authorization is missing")]
    MissingAuthorization,
    #[error("the fact identity does not match the audit key")]
    FactIdentityMismatch,
    #[error("the fact authorization does not match the audit key")]
    FactAuthorizationMismatch,
    #[error("an identity-probe fact cannot carry grant fields")]
    IdentityProbeHasGrantFields,
}
