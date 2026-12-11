//! FILE_IMPORT workload grant decisions (ADR 0108 step 5, ADR 0109).
//!
//! Connector control is the only writer of these grants. The checks here run
//! at issuance and again at renewal; the relay and the Files worker repeat the
//! provider-account check on every use.

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogonai_proto::connections::grants::v1alpha1 as v1;
use trogonai_proto::connections::types::v1alpha1::{
    self as types, ConnectionUseMode, HttpMethod, ProviderIdentityComponent, WorkloadPurpose,
};
use trogonai_proto::platform::workload_identity::v1alpha1::{RegistrationBinding, WorkloadRole};
use trogonai_proto::policy::connection_permissions::v1alpha1::ConnectionCeiling;
use trogonai_proto::policy::subjects::v1alpha1::{PolicyRuleRef, PolicySubject, policy_subject};

use super::constants::FILE_IMPORT_GRANT_MAX_LIFETIME_SECONDS;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkloadGrantError {
    #[error("the workload registration is not live for the Files role")]
    RegistrationNotLive,
    #[error("the workload registration belongs to another tenant")]
    RegistrationTenantMismatch,
    #[error("the requested purpose is not FILE_IMPORT")]
    WrongPurpose,
    #[error("the connection is not active")]
    ConnectionInactive,
    #[error("the connection's provider account does not match the file's provider account")]
    ProviderAccountMismatch,
    #[error("no connection permit admits the Files workload")]
    PermitMissing,
    #[error("the connection permit does not name the Files workload")]
    PermitSubjectMismatch,
    #[error("the connection permit does not admit FILE_IMPORT")]
    PermitPurposeMissing,
    #[error("the permit ceiling has no HTTP request restriction for an HTTP proxy grant")]
    PermitCeilingMissingHttp,
    #[error("the connector release declares no FILE_IMPORT rules for the binding")]
    ReleaseRuleMissing,
    #[error("the connector release's FILE_IMPORT rules are not GET-only on the binding host")]
    ReleaseRuleInvalid,
    #[error("the permit ceiling leaves no FILE_IMPORT authority")]
    AuthorityCeilingEmpty,
    #[error("the grant expiry is outside the workload grant bounds")]
    ExpiryOutOfBounds,
    #[error("the grant terms are not workload-held")]
    NotWorkloadHeld,
    #[error("renewal would change a term that is fixed at issuance")]
    RenewalChangedTerms,
    #[error("the revocation reason is not a workload revocation")]
    InvalidRevocationReason,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileImportGrantRequest {
    pub grant_id: types::ConnectionGrantId,
    pub purpose: WorkloadPurpose,
    pub provider_account: Option<ProviderIdentityComponent>,
    pub expires_at: Timestamp,
}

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
    pub provider_account: Option<ProviderIdentityComponent>,
    pub file_import_rules: Vec<types::HttpRequestRule>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadPermitFacts {
    pub subject: PolicySubject,
    pub purposes: Vec<WorkloadPurpose>,
    pub ceiling: Option<ConnectionCeiling>,
    pub rule_ref: PolicyRuleRef,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadGrantFacts {
    pub tenant_id: String,
    pub resource_parent: types::ProjectResourceParent,
    pub registration: RegistrationBinding,
    pub registration_expires_at: Timestamp,
    pub connection: WorkloadConnectionFacts,
    pub permit: Option<WorkloadPermitFacts>,
    pub scopes: Vec<types::ProviderScope>,
    pub proxy_binding: types::ProxyBinding,
    pub confirmation_key_thumbprint: types::Digest,
}

pub fn decide_file_import_grant(
    facts: &WorkloadGrantFacts,
    request: &FileImportGrantRequest,
    now: &Timestamp,
) -> Result<v1::ConnectionGrantTerms, WorkloadGrantError> {
    if request.purpose != WorkloadPurpose::FileImport {
        return Err(WorkloadGrantError::WrongPurpose);
    }
    validate_registration(facts, now)?;
    if !facts.connection.active {
        return Err(WorkloadGrantError::ConnectionInactive);
    }
    let provider_account = checked_provider_account(facts, request)?;
    let permit = facts.permit.as_ref().ok_or(WorkloadGrantError::PermitMissing)?;
    if !permit_names_files(permit) {
        return Err(WorkloadGrantError::PermitSubjectMismatch);
    }
    if !permit
        .purposes
        .iter()
        .any(|purpose| *purpose == WorkloadPurpose::FileImport)
    {
        return Err(WorkloadGrantError::PermitPurposeMissing);
    }
    if facts.connection.file_import_rules.is_empty() {
        return Err(WorkloadGrantError::ReleaseRuleMissing);
    }
    validate_release_rules(&facts.connection.file_import_rules, &facts.proxy_binding)?;
    let http_requests = match permit
        .ceiling
        .as_ref()
        .and_then(|ceiling| ceiling.http_requests.as_option())
    {
        Some(permit_rules) => {
            let rules = intersect_rules(&facts.connection.file_import_rules, &permit_rules.rules);
            if rules.is_empty() {
                return Err(WorkloadGrantError::AuthorityCeilingEmpty);
            }
            rules
        }
        None => facts.connection.file_import_rules.clone(),
    };
    validate_expiry(request, facts, now)?;
    Ok(v1::ConnectionGrantTerms {
        connection_ref: MessageField::some(facts.connection.connection_ref.clone()),
        authorization_generation: facts.connection.authorization_generation,
        authority_ceiling: MessageField::some(types::AuthorityCeiling {
            scopes: facts.scopes.clone(),
            http_requests: MessageField::some(types::HttpRequestRestrictions { rules: http_requests }),
        }),
        mode: ConnectionUseMode::HttpProxy.into(),
        confirmation_key_thumbprint: MessageField::some(facts.confirmation_key_thumbprint.clone()),
        audience: v1::ConnectionGrantAudience::HttpProxy.into(),
        admitting_permit_ref: MessageField::some(permit.rule_ref.clone()),
        expires_at: MessageField::some(request.expires_at.clone()),
        proxy_binding: MessageField::some(facts.proxy_binding.clone()),
        resource_parent: MessageField::some(facts.resource_parent.clone()),
        mcp_binding: MessageField::none(),
        holder: Some(
            v1::WorkloadHolder {
                workload: MessageField::some(facts.registration.clone()),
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
    request: &FileImportGrantRequest,
    now: &Timestamp,
) -> Result<v1::ConnectionGrantTerms, WorkloadGrantError> {
    let holder = existing.workload_holder().ok_or(WorkloadGrantError::NotWorkloadHeld)?;
    if holder.purpose.as_known() != Some(WorkloadPurpose::FileImport) {
        return Err(WorkloadGrantError::WrongPurpose);
    }
    if holder.provider_account.as_option() != request.provider_account.as_ref() {
        return Err(WorkloadGrantError::ProviderAccountMismatch);
    }
    let current_expiry = existing
        .expires_at
        .as_option()
        .ok_or(WorkloadGrantError::ExpiryOutOfBounds)?;
    if !timestamp_gt(&request.expires_at, current_expiry) {
        return Err(WorkloadGrantError::ExpiryOutOfBounds);
    }
    let candidate = decide_file_import_grant(facts, request, now)?;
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
    now: &Timestamp,
) -> Result<(), WorkloadGrantError> {
    let holder = existing.workload_holder().ok_or(WorkloadGrantError::NotWorkloadHeld)?;
    let request = FileImportGrantRequest {
        grant_id: types::ConnectionGrantId::default(),
        purpose: holder.purpose.as_known().ok_or(WorkloadGrantError::WrongPurpose)?,
        provider_account: holder.provider_account.as_option().cloned(),
        expires_at: existing
            .expires_at
            .as_option()
            .cloned()
            .ok_or(WorkloadGrantError::ExpiryOutOfBounds)?,
    };
    let candidate = decide_file_import_grant(facts, &request, now)?;
    if candidate != *existing {
        return Err(WorkloadGrantError::RenewalChangedTerms);
    }
    Ok(())
}

pub fn validate_workload_revocation(reason: v1::ConnectionGrantRevocationReason) -> Result<(), WorkloadGrantError> {
    if reason == v1::ConnectionGrantRevocationReason::WorkloadRegistrationEnded {
        Ok(())
    } else {
        Err(WorkloadGrantError::InvalidRevocationReason)
    }
}

fn validate_registration(facts: &WorkloadGrantFacts, now: &Timestamp) -> Result<(), WorkloadGrantError> {
    let registration = &facts.registration;
    if registration.role.as_known() != Some(WorkloadRole::Files)
        || registration.spiffe_id.is_empty()
        || registration.tenant.is_empty()
        || registration.project.is_empty()
        || !timestamp_gt(&facts.registration_expires_at, now)
    {
        return Err(WorkloadGrantError::RegistrationNotLive);
    }
    if registration.tenant != facts.tenant_id {
        return Err(WorkloadGrantError::RegistrationTenantMismatch);
    }
    Ok(())
}

fn checked_provider_account(
    facts: &WorkloadGrantFacts,
    request: &FileImportGrantRequest,
) -> Result<Option<ProviderIdentityComponent>, WorkloadGrantError> {
    match (&request.provider_account, &facts.connection.provider_account) {
        (Some(requested), Some(connection)) if requested.value == connection.value => Ok(Some(requested.clone())),
        (None, None) if facts.connection.anonymous => Ok(None),
        _ => Err(WorkloadGrantError::ProviderAccountMismatch),
    }
}

fn permit_names_files(permit: &WorkloadPermitFacts) -> bool {
    matches!(
        permit.subject.subject.as_ref(),
        Some(policy_subject::Subject::WorkloadRole(role))
            if role.as_known() == Some(WorkloadRole::Files)
    )
}

fn validate_release_rules(
    rules: &[types::HttpRequestRule],
    binding: &types::ProxyBinding,
) -> Result<(), WorkloadGrantError> {
    let upstream = binding
        .upstream
        .as_option()
        .ok_or(WorkloadGrantError::ReleaseRuleInvalid)?;
    if rules.iter().any(|rule| {
        rule.host.as_option() != Some(upstream)
            || rule.methods.len() != 1
            || rule.methods[0].as_known() != Some(HttpMethod::Get)
            || !rule.path_prefix.starts_with('/')
    }) {
        return Err(WorkloadGrantError::ReleaseRuleInvalid);
    }
    Ok(())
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
    request: &FileImportGrantRequest,
    facts: &WorkloadGrantFacts,
    now: &Timestamp,
) -> Result<(), WorkloadGrantError> {
    let latest =
        add_seconds(now, FILE_IMPORT_GRANT_MAX_LIFETIME_SECONDS).ok_or(WorkloadGrantError::ExpiryOutOfBounds)?;
    if !timestamp_gt(&request.expires_at, now)
        || timestamp_gt(&request.expires_at, &latest)
        || timestamp_gt(&request.expires_at, &facts.registration_expires_at)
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
