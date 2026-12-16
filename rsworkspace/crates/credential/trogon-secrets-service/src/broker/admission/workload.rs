//! The personal OAuth model profile is the only workload authorized to
//! acquire through this broker. Files retains its separate release path.
//! The relay checks the live workload key. Its protected acceptance and
//! the activated grant must agree on the replica and its scope.

use buffa::MessageField;
use trogonai_proto::connections::audit::v1alpha1::WorkloadUse;
use trogonai_proto::connections::catalog::v1alpha1::{ApiDestination, ProxyProfile, credential_injection};
use trogonai_proto::connections::grants::v1alpha1::WorkloadHolder;
use trogonai_proto::connections::types::v1alpha1::{
    ConnectionGrantRef, ConnectionUseMode, CredentialRoleName, ProjectResourceParent, ProviderSubjectKind,
    connection_owner, provider_app_parent,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_proto::policy::connection_permissions::v1alpha1::{ConnectionPermit, WorkloadPurpose};
use trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_proto::policy::subjects::v1alpha1::{PolicyRuleRef, policy_subject};
use trogonai_proto::secrets::broker::v1alpha1::{AcquisitionAcceptance, acquisition_method, connector_credential_use};

use super::{AdmissionError, ConnectionObservation, ConnectionStanding, GrantObservation, PermitObservation};

fn check_principal<'a>(
    principal: Option<&'a WorkloadPrincipal>,
    tenant: &NodeId,
    custody: &ProjectResourceParent,
) -> Result<&'a WorkloadPrincipal, AdmissionError> {
    principal
        .filter(|principal| {
            principal.role.as_known() == Some(WorkloadRole::LlmGateway)
                && principal.tenant == tenant.value
                && !principal.tenant.is_empty()
                && !principal.project.is_empty()
                && principal.project == custody.project_id.value
                && !principal.spiffe_id.is_empty()
                && principal.application_id.is_none()
        })
        .ok_or(AdmissionError::Denied("gateway principal"))
}

pub(super) fn principal<'a>(usage: &'a WorkloadUse, tenant: &NodeId) -> Result<&'a WorkloadPrincipal, AdmissionError> {
    if usage.purpose.as_known() != Some(WorkloadPurpose::ModelInference)
        || usage.file_import_id.is_set()
        || usage.provider_account.is_set()
    {
        return Err(AdmissionError::Denied("gateway use"));
    }
    check_principal(usage.principal.as_option(), tenant, &usage.grant_ref.resource_parent)
}

pub(super) fn holder_principal<'a>(
    holder: &'a WorkloadHolder,
    tenant: &NodeId,
    custody: &ProjectResourceParent,
) -> Result<&'a WorkloadPrincipal, AdmissionError> {
    if holder.purpose.as_known() != Some(WorkloadPurpose::ModelInference) || holder.provider_account.is_set() {
        return Err(AdmissionError::Denied("gateway holder"));
    }
    check_principal(holder.principal.as_option(), tenant, custody)
}

pub(super) fn audited_use(
    holder: &WorkloadHolder,
    grant: &ConnectionGrantRef,
    tenant: &NodeId,
) -> Result<WorkloadUse, AdmissionError> {
    holder_principal(holder, tenant, &grant.resource_parent)?;
    Ok(WorkloadUse {
        grant_ref: MessageField::some(grant.clone()),
        principal: holder.principal.clone(),
        purpose: holder.purpose,
        file_import_id: MessageField::none(),
        provider_account: MessageField::none(),
    })
}

fn gateway_subject(rule: &PolicyRuleRef) -> bool {
    matches!(rule.subject.subject.as_ref(), Some(policy_subject::Subject::Workload(role)) if role.as_known() == Some(WorkloadRole::LlmGateway))
}

/// Used for replay, runtime correlation and custody dispatch. Reject both
/// missing and ambiguous authority even when decoding historical snapshots.
pub(in crate::broker) fn accepted_grant<'a>(
    acceptance: &'a AcquisitionAcceptance,
    tenant: Option<&NodeId>,
) -> Option<&'a ConnectionGrantRef> {
    match (acceptance.granted_use.as_option(), acceptance.workload_use.as_option()) {
        (Some(session), None) => session.grant_ref.as_option(),
        (None, Some(usage)) => {
            principal(usage, tenant?).ok()?;
            let permit = acceptance.permit_ref.as_option()?;
            let delegation = acceptance.delegated_use.as_option()?;
            let grant = usage.grant_ref.as_option()?;
            if !matches!(
                acceptance.r#use.binding,
                Some(connector_credential_use::Binding::HttpProxy(_))
            ) || !matches!(
                acceptance.method.method,
                Some(acquisition_method::Method::StoredOauth(_))
            ) || !gateway_subject(permit)
                || !gateway_subject(acceptance.egress_policy_ref.as_option()?)
                || delegation.delegating_permit_ref.as_option() != Some(permit)
                || delegation.owner.as_option().is_none_or(|owner| owner.value.is_empty())
                || grant.resource_parent.as_option()? != acceptance.connection_ref.resource_parent.as_option()?
            {
                return None;
            }
            Some(grant)
        }
        _ => None,
    }
}

// The OAuth account is bound by its live connection claim and fingerprint.
// The optional ProviderAccountRef on a workload holder only selects a Files
// destination (Slack or GitHub) and must remain absent for model calls.
fn personal_oauth(connection: &ConnectionObservation, role: &CredentialRoleName) -> bool {
    let auth = &connection.authorization;
    let account = &auth.provider_account;
    let [credential] = auth.bindings.as_slice() else {
        return false;
    };
    let Some(app) = connection.provider_app_ref.as_ref() else {
        return false;
    };
    let scoped_app = match app.resource_parent.scope.as_ref() {
        Some(provider_app_parent::Scope::Platform(_)) => true,
        Some(provider_app_parent::Scope::Project(parent)) => {
            connection.connection_ref.resource_parent.as_option() == Some(parent.as_ref())
        }
        _ => false,
    };
    scoped_app
        && !app.provider_app_id.value.is_empty()
        && connection.configuration.contract_version == "1"
        && connection.configuration.actor_subject_kind.as_known() == Some(ProviderSubjectKind::User)
        && !auth.attempt_id.value.is_empty()
        && auth.provisioning.is_unset()
        && account.subject_kind.as_known() == Some(ProviderSubjectKind::User)
        && account.fingerprint.value.len() == 32
        && account.fingerprint.generation > 0
        && !auth.account_claim_id.value.is_empty()
        && credential.role.as_option() == Some(role)
        && !credential.secret_ref.id.is_empty()
        && credential.binding_generation > 0
        && !credential.borrowed
}

pub(super) fn validate_model(
    grant: &GrantObservation,
    standing: &ConnectionStanding,
    proxy: &ProxyProfile,
    api: &ApiDestination,
    role: &CredentialRoleName,
    destination: &EgressHost,
) -> Result<(), AdmissionError> {
    #[cfg(feature = "connector-authority")]
    let valid_terms = trogon_connector_control::connection_grants::workload::valid_model_grant_terms(&grant.terms);
    #[cfg(not(feature = "connector-authority"))]
    let valid_terms = false;
    if !valid_terms {
        return Err(AdmissionError::Denied("gateway grant"));
    }
    let connection = &standing.connection;
    let mut injections = proxy
        .credential_injections
        .iter()
        .filter(|entry| entry.role.as_option() == Some(role));
    if !matches!(connection.owner.owner.as_ref(), Some(connection_owner::Owner::Person(person))
            if person.principal_id.as_option().is_some_and(|id| !id.value.is_empty()))
        || !personal_oauth(connection, role)
        || destination.port != 443
        || api.file_import_rules.is_set()
        || !matches!(
            injections.next().and_then(|entry| entry.placement.as_ref()),
            Some(credential_injection::Placement::Bearer(_))
        )
        || injections.next().is_some()
        || !grant
            .terms
            .authority_ceiling
            .http_requests
            .rules
            .iter()
            .all(|rule| rule.host.as_option() == Some(destination) && proxy.restrictions.rules.contains(rule))
    {
        return Err(AdmissionError::Denied("gateway model profile"));
    }
    Ok(())
}

pub(super) fn validate_permit(
    observed: &PermitObservation,
    grant: &GrantObservation,
    permit: &ConnectionPermit,
    destination: &EgressHost,
) -> Result<(), AdmissionError> {
    // A changed owner permit requires a new workload grant. Never release
    // under a revision different from the one in the delegation evidence.
    if !gateway_subject(&observed.policy_ref)
        || grant.terms.admitting_permit_ref.as_option() != Some(&observed.policy_ref)
        || permit.workload_purposes.as_slice() != [buffa::EnumValue::from(WorkloadPurpose::ModelInference)]
        || permit.modes.as_slice() != [buffa::EnumValue::from(ConnectionUseMode::HttpProxy)]
        || !permit.ceiling.mcp_tools.is_empty()
        || permit.ceiling.http_requests != grant.terms.authority_ceiling.http_requests
        || permit
            .ceiling
            .http_requests
            .rules
            .iter()
            .any(|rule| rule.host.as_option() != Some(destination))
    {
        return Err(AdmissionError::Denied("gateway permit"));
    }
    Ok(())
}
