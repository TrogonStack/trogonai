//! Workload grants for Files (ADR 0109) and standalone LLM Gateway.
//!
//! Connector control verifies the same authority on preparation, activation
//! and renewal. The relay separately checks the live grant on each use.

mod model;
pub use model::{WorkloadModelReleaseFacts, valid_model_grant_terms, valid_model_permit_ceiling};

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    self as types, ConnectionOwner, ConnectionUseMode, ProviderAccountRef,
};
use trogonai_connections_proto::grants::v1alpha1 as v1;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicyRuleRef, PolicySubject, policy_subject};
use trogonai_policy_proto::connection_permissions::v1alpha1::{
    ConnectionCeiling, ConnectionTarget, WorkloadPurpose, connection_target,
};

use super::constants::{MAX_SLACK_TEAM_ID_LEN, WORKLOAD_GRANT_MAX_LIFETIME_SECONDS};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkloadGrantError {
    #[error("the requested connection does not match the authorized facts")]
    ConnectionTargetMismatch,
    #[error("the requested proxy binding does not match the authorized facts")]
    BindingTargetMismatch,
    #[error("the workload registration is not live for the required role")]
    RegistrationNotLive,
    #[error("the workload registration belongs to another tenant")]
    RegistrationTenantMismatch,
    #[error("the workload registration belongs to another project")]
    RegistrationProjectMismatch,
    #[error("the caller is not the replica and proof key that holds the grant")]
    CallerMismatch,
    #[error("the requested workload purpose is invalid")]
    WrongPurpose,
    #[error("the connection is not active")]
    ConnectionInactive,
    #[error("the connection belongs to another custody project")]
    ConnectionParentMismatch,
    #[error("the connection and release references do not match")]
    ReleaseMismatch,
    #[error("the release and proxy binding do not match")]
    BindingMismatch,
    #[error("the provider account does not match the workload purpose or connection")]
    ProviderAccountMismatch,
    #[error("no connection permit admits the requested workload")]
    PermitMissing,
    #[error("the connection permit does not name the requested workload")]
    PermitSubjectMismatch,
    #[error("the connection permit does not admit the workload purpose")]
    PermitPurposeMissing,
    #[error("the connection permit does not admit HTTP_PROXY")]
    PermitModeMissing,
    #[error("the connection permit ceiling has no HTTP_PROXY restriction")]
    PermitCeilingModeMissing,
    #[error("the connection permit does not reach this connection")]
    PermitTargetMismatch,
    #[error("a person-owned connection needs the owner's exact permit")]
    PermitOwnerMismatch,
    #[error("the connection permit names another connector")]
    PermitConnectorMismatch,
    #[error("the connection permit's scope allowlist excludes the granted scopes")]
    PermitScopeExceeded,
    #[error("the connector release declares no rules for the workload binding")]
    ReleaseRuleMissing,
    #[error("the connector release rules are invalid for the workload binding")]
    ReleaseRuleInvalid,
    #[error("the permit ceiling leaves no workload authority")]
    AuthorityCeilingEmpty,
    #[error("the grant expiry is outside the workload grant bounds")]
    ExpiryOutOfBounds,
    #[error("the grant has already expired")]
    RenewalAfterExpiry,
    #[error("the grant terms are not workload-held")]
    NotWorkloadHeld,
    #[error("renewal would change a term that is fixed at issuance")]
    RenewalChangedTerms,
    #[error("the revocation reason is not a workload revocation")]
    InvalidRevocationReason,
}

/// The authenticated context of the workload replica asking for a grant.
///
/// The authority adapter builds this from the attested registration and the
/// proof key registered with it. It is never decoded from request data.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadCaller {
    pub principal: WorkloadPrincipal,
    pub registration_expires_at: Timestamp,
    pub confirmation_key_thumbprint: types::Digest,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadGrantRequest {
    pub grant_id: types::ConnectionGrantId,
    pub connection_ref: types::ConnectionRef,
    pub proxy_binding_id: types::ProxyBindingId,
    pub purpose: WorkloadPurpose,
    pub provider_account: Option<ProviderAccountRef>,
    pub expires_at: Timestamp,
}

/// Compatibility name for Files callers.
pub type FileImportGrantRequest = WorkloadGrantRequest;

#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadGrantCommand {
    pub grant_id: types::ConnectionGrantId,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadGrantRenewal {
    pub grant_id: types::ConnectionGrantId,
    pub expires_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadConnectionFacts {
    pub connection_ref: types::ConnectionRef,
    pub authorization_generation: u64,
    pub active: bool,
    pub anonymous: bool,
    pub provider_account: Option<ProviderAccountRef>,
    pub granted_scopes: Vec<types::ProviderScope>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadReleaseFacts {
    pub connector_release_ref: types::ConnectorReleaseRef,
    pub connector_id: types::ConnectorId,
    pub api_destination_id: types::ApiDestinationId,
    pub transport_profile: types::HttpTransportProfile,
    pub file_import_rules: Vec<types::HttpRequestRule>,
    pub model: Option<WorkloadModelReleaseFacts>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadPermitFacts {
    pub subject: PolicySubject,
    pub target: ConnectionTarget,
    pub modes: Vec<ConnectionUseMode>,
    pub purposes: Vec<WorkloadPurpose>,
    pub ceiling: Option<ConnectionCeiling>,
    pub rule_ref: PolicyRuleRef,
    /// The person who created a delegation for a person-owned connection.
    pub grantor: Option<types::PrincipalId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadGrantFacts {
    pub tenant_id: String,
    pub resource_parent: types::ProjectResourceParent,
    pub workload_project: String,
    pub connection: WorkloadConnectionFacts,
    pub owner: ConnectionOwner,
    pub release: WorkloadReleaseFacts,
    pub permit: Option<WorkloadPermitFacts>,
    pub proxy_binding: types::ProxyBinding,
}

pub fn decide_file_import_grant(
    facts: &WorkloadGrantFacts,
    caller: &WorkloadCaller,
    request: &WorkloadGrantRequest,
    now: &Timestamp,
) -> Result<v1::ConnectionGrantTerms, WorkloadGrantError> {
    if request.purpose != WorkloadPurpose::FileImport {
        return Err(WorkloadGrantError::WrongPurpose);
    }
    decide_workload_grant(facts, caller, request, now)
}

pub fn decide_workload_grant(
    facts: &WorkloadGrantFacts,
    caller: &WorkloadCaller,
    request: &WorkloadGrantRequest,
    now: &Timestamp,
) -> Result<v1::ConnectionGrantTerms, WorkloadGrantError> {
    let (role, profile) = match request.purpose {
        WorkloadPurpose::FileImport => (WorkloadRole::Files, types::HttpTransportProfile::FiniteBufferedHttpsV1),
        WorkloadPurpose::ModelInference => (WorkloadRole::LlmGateway, types::HttpTransportProfile::ModelSseHttpsV1),
        _ => return Err(WorkloadGrantError::WrongPurpose),
    };
    validate_caller(facts, caller, role, now)?;
    validate_connection(facts, profile)?;
    validate_request_target(facts, request)?;
    let permit = facts.permit.as_ref().ok_or(WorkloadGrantError::PermitMissing)?;
    validate_permit(facts, permit, role, request.purpose)?;
    let (provider_account, http_requests) = match request.purpose {
        WorkloadPurpose::FileImport => {
            let account = checked_provider_account(facts, request)?;
            validate_release_rules(&facts.release.file_import_rules, &facts.proxy_binding)?;
            (account, permit_http_rules(facts, permit)?)
        }
        WorkloadPurpose::ModelInference => (None, model::model_rules(facts, request, permit)?),
        _ => return Err(WorkloadGrantError::WrongPurpose),
    };
    validate_expiry(request, caller, now)?;
    Ok(v1::ConnectionGrantTerms {
        connection_ref: MessageField::some(facts.connection.connection_ref.clone()),
        authorization_generation: facts.connection.authorization_generation,
        authority_ceiling: MessageField::some(types::AuthorityCeiling {
            scopes: facts.connection.granted_scopes.clone(),
            http_requests: MessageField::some(types::HttpRequestRestrictions { rules: http_requests }),
        }),
        mode: ConnectionUseMode::HttpProxy.into(),
        confirmation_key_thumbprint: MessageField::some(caller.confirmation_key_thumbprint.clone()),
        audience: v1::ConnectionGrantAudience::HttpProxy.into(),
        admitting_permit_ref: MessageField::some(permit.rule_ref.clone()),
        expires_at: MessageField::some(request.expires_at.clone()),
        proxy_binding: MessageField::some(facts.proxy_binding.clone()),
        resource_parent: MessageField::some(facts.resource_parent.clone()),
        mcp_binding: MessageField::none(),
        holder: Some(
            v1::WorkloadHolder {
                principal: MessageField::some(caller.principal.clone()),
                purpose: request.purpose.into(),
                provider_account: provider_account.into(),
            }
            .into(),
        ),
    })
}

pub fn renew_file_import_grant(
    existing: &v1::ConnectionGrantTerms,
    facts: &WorkloadGrantFacts,
    caller: &WorkloadCaller,
    request: &WorkloadGrantRequest,
    now: &Timestamp,
) -> Result<v1::ConnectionGrantTerms, WorkloadGrantError> {
    if request.purpose != WorkloadPurpose::FileImport {
        return Err(WorkloadGrantError::WrongPurpose);
    }
    renew_workload_grant(existing, facts, caller, request, now)
}

pub fn renew_workload_grant(
    existing: &v1::ConnectionGrantTerms,
    facts: &WorkloadGrantFacts,
    caller: &WorkloadCaller,
    request: &WorkloadGrantRequest,
    now: &Timestamp,
) -> Result<v1::ConnectionGrantTerms, WorkloadGrantError> {
    let holder = workload_holder(existing).ok_or(WorkloadGrantError::NotWorkloadHeld)?;
    if holder.purpose.as_known() != Some(request.purpose) {
        return Err(WorkloadGrantError::WrongPurpose);
    }
    if holder.provider_account.as_option() != request.provider_account.as_ref() {
        return Err(WorkloadGrantError::ProviderAccountMismatch);
    }
    require_same_caller(existing, caller)?;
    let current_expiry = existing
        .expires_at
        .as_option()
        .ok_or(WorkloadGrantError::ExpiryOutOfBounds)?;
    if !timestamp_gt(current_expiry, now) {
        return Err(WorkloadGrantError::RenewalAfterExpiry);
    }
    if !timestamp_gt(&request.expires_at, current_expiry) {
        return Err(WorkloadGrantError::ExpiryOutOfBounds);
    }
    let candidate = decide_workload_grant(facts, caller, request, now)?;
    let mut expected = existing.clone();
    expected.expires_at = candidate.expires_at.clone();
    if candidate != expected {
        return Err(WorkloadGrantError::RenewalChangedTerms);
    }
    Ok(candidate)
}

pub fn validate_file_import_grant(
    existing: &v1::ConnectionGrantTerms,
    facts: &WorkloadGrantFacts,
    caller: &WorkloadCaller,
    now: &Timestamp,
) -> Result<(), WorkloadGrantError> {
    let holder = workload_holder(existing).ok_or(WorkloadGrantError::NotWorkloadHeld)?;
    if holder.purpose.as_known() != Some(WorkloadPurpose::FileImport) {
        return Err(WorkloadGrantError::WrongPurpose);
    }
    validate_workload_grant(existing, facts, caller, now)
}

pub fn validate_workload_grant(
    existing: &v1::ConnectionGrantTerms,
    facts: &WorkloadGrantFacts,
    caller: &WorkloadCaller,
    now: &Timestamp,
) -> Result<(), WorkloadGrantError> {
    let holder = workload_holder(existing).ok_or(WorkloadGrantError::NotWorkloadHeld)?;
    require_same_caller(existing, caller)?;
    let (connection_ref, proxy_binding_id) = request_target(existing)?;
    let request = WorkloadGrantRequest {
        grant_id: types::ConnectionGrantId::default(),
        connection_ref,
        proxy_binding_id,
        purpose: holder.purpose.as_known().ok_or(WorkloadGrantError::WrongPurpose)?,
        provider_account: holder.provider_account.as_option().cloned(),
        expires_at: existing
            .expires_at
            .as_option()
            .cloned()
            .ok_or(WorkloadGrantError::ExpiryOutOfBounds)?,
    };
    let candidate = decide_workload_grant(facts, caller, &request, now)?;
    if candidate != *existing {
        return Err(WorkloadGrantError::RenewalChangedTerms);
    }
    Ok(())
}

pub fn validate_workload_revocation(reason: v1::ConnectionGrantRevocationReason) -> Result<(), WorkloadGrantError> {
    if !matches!(
        reason,
        v1::ConnectionGrantRevocationReason::ConnectionRevoked | v1::ConnectionGrantRevocationReason::PermitRemoved
    ) {
        return Err(WorkloadGrantError::InvalidRevocationReason);
    }
    Ok(())
}

pub(crate) fn require_same_caller(
    existing: &v1::ConnectionGrantTerms,
    caller: &WorkloadCaller,
) -> Result<(), WorkloadGrantError> {
    let holder = workload_holder(existing).ok_or(WorkloadGrantError::NotWorkloadHeld)?;
    if holder.principal.as_option() != Some(&caller.principal)
        || existing.confirmation_key_thumbprint.as_option() != Some(&caller.confirmation_key_thumbprint)
    {
        return Err(WorkloadGrantError::CallerMismatch);
    }
    Ok(())
}

pub(crate) fn workload_holder(terms: &v1::ConnectionGrantTerms) -> Option<&v1::WorkloadHolder> {
    match terms.holder.as_ref() {
        Some(v1::connection_grant_terms::Holder::Workload(holder)) => Some(holder),
        _ => None,
    }
}

pub(crate) fn request_target(
    terms: &v1::ConnectionGrantTerms,
) -> Result<(types::ConnectionRef, types::ProxyBindingId), WorkloadGrantError> {
    let connection_ref = terms
        .connection_ref
        .as_option()
        .cloned()
        .ok_or(WorkloadGrantError::ConnectionTargetMismatch)?;
    let proxy_binding_id = terms
        .proxy_binding
        .as_option()
        .and_then(|binding| binding.binding_id.as_option())
        .cloned()
        .ok_or(WorkloadGrantError::BindingTargetMismatch)?;
    Ok((connection_ref, proxy_binding_id))
}

fn validate_request_target(
    facts: &WorkloadGrantFacts,
    request: &WorkloadGrantRequest,
) -> Result<(), WorkloadGrantError> {
    if facts.connection.connection_ref != request.connection_ref {
        return Err(WorkloadGrantError::ConnectionTargetMismatch);
    }
    if facts.proxy_binding.binding_id.as_option() != Some(&request.proxy_binding_id) {
        return Err(WorkloadGrantError::BindingTargetMismatch);
    }
    Ok(())
}

fn validate_caller(
    facts: &WorkloadGrantFacts,
    caller: &WorkloadCaller,
    role: WorkloadRole,
    now: &Timestamp,
) -> Result<(), WorkloadGrantError> {
    let principal = &caller.principal;
    if principal.role.as_known() != Some(role)
        || principal.spiffe_id.is_empty()
        || principal.tenant.is_empty()
        || principal.project.is_empty()
        || principal.application_id.is_some()
        || !timestamp_gt(&caller.registration_expires_at, now)
        || caller.confirmation_key_thumbprint.algorithm != "sha256"
        || caller.confirmation_key_thumbprint.value.len() != 32
    {
        return Err(WorkloadGrantError::RegistrationNotLive);
    }
    if principal.tenant != facts.tenant_id {
        return Err(WorkloadGrantError::RegistrationTenantMismatch);
    }
    if principal.project != facts.workload_project
        || (role == WorkloadRole::LlmGateway && principal.project != facts.resource_parent.project_id.value)
    {
        return Err(WorkloadGrantError::RegistrationProjectMismatch);
    }
    Ok(())
}

fn validate_connection(
    facts: &WorkloadGrantFacts,
    profile: types::HttpTransportProfile,
) -> Result<(), WorkloadGrantError> {
    let connection = &facts.connection;
    if !connection.active || connection.authorization_generation == 0 {
        return Err(WorkloadGrantError::ConnectionInactive);
    }
    if facts
        .resource_parent
        .project_id
        .as_option()
        .is_none_or(|project| project.value.is_empty())
        || connection.connection_ref.resource_parent.as_option() != Some(&facts.resource_parent)
    {
        return Err(WorkloadGrantError::ConnectionParentMismatch);
    }
    let release_ref = &facts.release.connector_release_ref;
    if connection.connection_ref.connector_release_ref.as_option() != Some(release_ref)
        || release_ref
            .release_id
            .as_option()
            .is_none_or(|release| release.value.is_empty())
        || release_ref
            .definition_digest
            .as_option()
            .is_none_or(|digest| digest.algorithm != "sha256" || digest.value.len() != 32)
        || release_ref
            .resource_parent
            .as_option()
            .and_then(|parent| parent.connector_id.as_option())
            != Some(&facts.release.connector_id)
        || facts.release.connector_id.value.is_empty()
    {
        return Err(WorkloadGrantError::ReleaseMismatch);
    }
    let binding = &facts.proxy_binding;
    if binding.binding_id.as_option().is_none_or(|id| id.value.is_empty())
        || binding.relay_origin.is_empty()
        || binding
            .upstream
            .as_option()
            .is_none_or(|upstream| upstream.host.is_empty() || upstream.port == 0)
        || binding
            .api_destination_id
            .as_option()
            .is_none_or(|id| id.value.is_empty())
        || facts.release.api_destination_id != binding.api_destination_id.as_option().cloned().unwrap_or_default()
        || facts.release.transport_profile != profile
        || binding.transport_profile.as_known() != Some(profile)
        || binding
            .credential_role
            .as_option()
            .is_some_and(|role| role.value.is_empty())
        || connection.anonymous == binding.credential_role.as_option().is_some()
    {
        return Err(WorkloadGrantError::BindingMismatch);
    }
    Ok(())
}

fn validate_permit(
    facts: &WorkloadGrantFacts,
    permit: &WorkloadPermitFacts,
    role: WorkloadRole,
    purpose: WorkloadPurpose,
) -> Result<(), WorkloadGrantError> {
    validate_owner(facts)?;
    if !matches!(permit.subject.subject.as_ref(), Some(policy_subject::Subject::Workload(actual)) if actual.as_known() == Some(role))
    {
        return Err(WorkloadGrantError::PermitSubjectMismatch);
    }
    if permit.rule_ref.subject.as_option() != Some(&permit.subject) {
        return Err(WorkloadGrantError::PermitSubjectMismatch);
    }
    if permit.purposes != [purpose] {
        return Err(WorkloadGrantError::PermitPurposeMissing);
    }
    if !permit.modes.is_empty() && !permit.modes.contains(&ConnectionUseMode::HttpProxy) {
        return Err(WorkloadGrantError::PermitModeMissing);
    }
    validate_permit_target(facts, permit)?;
    if let Some(ceiling) = permit.ceiling.as_ref() {
        if ceiling.connector_id.as_option() != Some(&facts.release.connector_id) {
            return Err(WorkloadGrantError::PermitConnectorMismatch);
        }
        if ceiling.scopes.is_empty() && ceiling.http_requests.is_unset() {
            return Err(WorkloadGrantError::PermitCeilingModeMissing);
        }
        if !ceiling.scopes.is_empty()
            && !facts
                .connection
                .granted_scopes
                .iter()
                .all(|scope| ceiling.scopes.contains(scope))
        {
            return Err(WorkloadGrantError::PermitScopeExceeded);
        }
    }
    Ok(())
}

fn validate_owner(facts: &WorkloadGrantFacts) -> Result<(), WorkloadGrantError> {
    let custody_project = facts
        .resource_parent
        .project_id
        .as_option()
        .ok_or(WorkloadGrantError::ConnectionParentMismatch)?;
    let valid = match facts.owner.owner.as_ref() {
        Some(types::connection_owner::Owner::Project(project))
            if project.project_id.as_option() == Some(custody_project) =>
        {
            true
        }
        Some(types::connection_owner::Owner::Workspace(workspace))
            if workspace
                .workspace
                .as_option()
                .is_some_and(|workspace| !workspace.value.is_empty()) =>
        {
            true
        }
        Some(types::connection_owner::Owner::Person(person))
            if person
                .principal_id
                .as_option()
                .is_some_and(|principal| !principal.value.is_empty()) =>
        {
            true
        }
        _ => false,
    };
    if !valid {
        return Err(WorkloadGrantError::PermitOwnerMismatch);
    }
    Ok(())
}

fn validate_permit_target(facts: &WorkloadGrantFacts, permit: &WorkloadPermitFacts) -> Result<(), WorkloadGrantError> {
    let connection_id = facts
        .connection
        .connection_ref
        .connection_id
        .as_option()
        .ok_or(WorkloadGrantError::PermitTargetMismatch)?;
    match permit.target.target.as_ref() {
        Some(connection_target::Target::ConnectionId(permitted)) => {
            if permitted.as_ref() != connection_id {
                return Err(WorkloadGrantError::PermitTargetMismatch);
            }
        }
        Some(connection_target::Target::Under(under)) => {
            if matches!(
                facts.owner.owner.as_ref(),
                Some(types::connection_owner::Owner::Person(_))
            ) {
                return Err(WorkloadGrantError::PermitOwnerMismatch);
            }
            let permitted_project = under
                .project_id
                .as_option()
                .ok_or(WorkloadGrantError::PermitTargetMismatch)?;
            let custody_project = facts
                .connection
                .connection_ref
                .resource_parent
                .as_option()
                .and_then(|parent| parent.project_id.as_option())
                .ok_or(WorkloadGrantError::PermitTargetMismatch)?;
            if permitted_project != custody_project {
                return Err(WorkloadGrantError::PermitTargetMismatch);
            }
        }
        None => return Err(WorkloadGrantError::PermitTargetMismatch),
    }
    if let Some(types::connection_owner::Owner::Person(person)) = facts.owner.owner.as_ref() {
        let owner_id = person
            .principal_id
            .as_option()
            .ok_or(WorkloadGrantError::PermitOwnerMismatch)?;
        if permit.grantor.as_ref() != Some(owner_id) {
            return Err(WorkloadGrantError::PermitOwnerMismatch);
        }
    }
    Ok(())
}

fn permit_http_rules(
    facts: &WorkloadGrantFacts,
    permit: &WorkloadPermitFacts,
) -> Result<Vec<types::HttpRequestRule>, WorkloadGrantError> {
    if facts.release.file_import_rules.is_empty() {
        return Err(WorkloadGrantError::ReleaseRuleMissing);
    }
    match permit
        .ceiling
        .as_ref()
        .and_then(|ceiling| ceiling.http_requests.as_option())
    {
        Some(permit_rules) => {
            let rules = intersect_rules(&facts.release.file_import_rules, &permit_rules.rules);
            if rules.is_empty() {
                return Err(WorkloadGrantError::AuthorityCeilingEmpty);
            }
            Ok(rules)
        }
        None => Ok(facts.release.file_import_rules.clone()),
    }
}

fn validate_release_rules(
    rules: &[types::HttpRequestRule],
    binding: &types::ProxyBinding,
) -> Result<(), WorkloadGrantError> {
    let upstream = binding
        .upstream
        .as_option()
        .ok_or(WorkloadGrantError::BindingMismatch)?;
    if rules.iter().any(|rule| {
        rule.host.as_option() != Some(upstream)
            || rule.methods.len() != 1
            || rule.methods[0].as_known() != Some(types::HttpMethod::Get)
            || !rule.path_prefix.starts_with('/')
            || rule.path_prefix.contains('?')
            || rule.path_prefix.contains('#')
    }) {
        return Err(WorkloadGrantError::ReleaseRuleInvalid);
    }
    Ok(())
}

fn checked_provider_account(
    facts: &WorkloadGrantFacts,
    request: &WorkloadGrantRequest,
) -> Result<Option<ProviderAccountRef>, WorkloadGrantError> {
    let account = match (
        &request.provider_account,
        &facts.connection.provider_account,
        facts.connection.anonymous,
    ) {
        (None, None, true) => Some(None),
        (Some(requested), Some(connection), false)
            if provider_account_ref_is_valid(requested) && requested == connection =>
        {
            Some(Some(requested.clone()))
        }
        _ => None,
    };
    if account.is_none() {
        return Err(WorkloadGrantError::ProviderAccountMismatch);
    }
    Ok(account.flatten())
}

pub(crate) fn provider_account_ref_is_valid(account: &ProviderAccountRef) -> bool {
    match account.account.as_ref() {
        Some(types::provider_account_ref::Account::SlackTeamId(team)) => {
            !team.is_empty() && team.chars().count() <= MAX_SLACK_TEAM_ID_LEN
        }
        Some(types::provider_account_ref::Account::GithubInstallationId(installation)) => *installation > 0,
        None => false,
    }
}

fn intersect_rules(
    release: &[types::HttpRequestRule],
    permit: &[types::HttpRequestRule],
) -> Vec<types::HttpRequestRule> {
    let mut intersected = Vec::new();
    for release_rule in release {
        for permit_rule in permit {
            if release_rule.host != permit_rule.host {
                continue;
            }
            let methods: Vec<_> = release_rule
                .methods
                .iter()
                .filter_map(|method| method.as_known())
                .filter(|method| {
                    permit_rule
                        .methods
                        .iter()
                        .any(|candidate| candidate.as_known() == Some(*method))
                })
                .map(Into::into)
                .collect();
            let Some(path_prefix) = narrower_prefix(&release_rule.path_prefix, &permit_rule.path_prefix) else {
                continue;
            };
            if methods.is_empty() {
                continue;
            }
            let rule = types::HttpRequestRule {
                host: release_rule.host.clone(),
                methods,
                path_prefix,
            };
            if !intersected.contains(&rule) {
                intersected.push(rule);
            }
        }
    }
    intersected
}

fn narrower_prefix(left: &str, right: &str) -> Option<String> {
    if left == right {
        return Some(left.to_owned());
    }
    if left.starts_with(right) && prefix_boundary(left, right.len()) {
        return Some(left.to_owned());
    }
    if right.starts_with(left) && prefix_boundary(right, left.len()) {
        return Some(right.to_owned());
    }
    None
}

fn prefix_boundary(longer: &str, prefix_len: usize) -> bool {
    longer[..prefix_len].ends_with('/') || longer.as_bytes().get(prefix_len) == Some(&b'/')
}

fn validate_expiry(
    request: &WorkloadGrantRequest,
    caller: &WorkloadCaller,
    now: &Timestamp,
) -> Result<(), WorkloadGrantError> {
    let latest = add_seconds(now, WORKLOAD_GRANT_MAX_LIFETIME_SECONDS).ok_or(WorkloadGrantError::ExpiryOutOfBounds)?;
    if !timestamp_gt(&request.expires_at, now)
        || timestamp_gt(&request.expires_at, &latest)
        || timestamp_gt(&request.expires_at, &caller.registration_expires_at)
    {
        return Err(WorkloadGrantError::ExpiryOutOfBounds);
    }
    Ok(())
}

fn timestamp_gt(left: &Timestamp, right: &Timestamp) -> bool {
    (left.seconds, left.nanos) > (right.seconds, right.nanos)
}

fn add_seconds(timestamp: &Timestamp, seconds: i64) -> Option<Timestamp> {
    Some(Timestamp {
        seconds: timestamp.seconds.checked_add(seconds)?,
        nanos: timestamp.nanos,
        ..Default::default()
    })
}
