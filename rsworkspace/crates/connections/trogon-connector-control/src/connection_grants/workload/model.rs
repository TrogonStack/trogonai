//! Constraints shared by the model grant writer and consumers of its history.

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{self as types, ConnectionUseMode};
use trogonai_connections_proto::catalog::v1alpha1 as catalog;
use trogonai_connections_proto::grants::v1alpha1 as v1;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicyRuleKind, policy_subject};
use trogonai_policy_proto::connection_permissions::v1alpha1::{ConnectionCeiling, WorkloadPurpose, connection_target};

use super::{WorkloadGrantError, WorkloadGrantFacts, WorkloadGrantRequest, WorkloadPermitFacts, workload_holder};

/// Extracted by the authority from the selected role and destination of the
/// pinned connector release. No credential material belongs in these facts.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadModelReleaseFacts {
    pub role: catalog::CredentialRoleDefinition,
    pub injection: catalog::CredentialInjection,
    pub destination: catalog::ApiDestination,
    pub restrictions: types::HttpRequestRestrictions,
}

pub(super) fn model_rules(
    facts: &WorkloadGrantFacts,
    request: &WorkloadGrantRequest,
    permit: &WorkloadPermitFacts,
) -> Result<Vec<types::HttpRequestRule>, WorkloadGrantError> {
    if facts.connection.anonymous || facts.connection.provider_account.is_some() || request.provider_account.is_some() {
        return Err(WorkloadGrantError::ProviderAccountMismatch);
    }
    if !matches!(facts.owner.owner, Some(types::connection_owner::Owner::Person(_))) {
        return Err(WorkloadGrantError::PermitOwnerMismatch);
    }
    if !matches!(permit.target.target, Some(connection_target::Target::ConnectionId(_))) {
        return Err(WorkloadGrantError::PermitTargetMismatch);
    }
    if permit.modes != [ConnectionUseMode::HttpProxy] {
        return Err(WorkloadGrantError::PermitModeMissing);
    }
    if permit.rule_ref.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission)
        || permit.rule_ref.stream_revision == 0
    {
        return Err(WorkloadGrantError::PermitMissing);
    }
    let binding = &facts.proxy_binding;
    let role = binding
        .credential_role
        .as_option()
        .ok_or(WorkloadGrantError::BindingMismatch)?;
    let model = facts
        .release
        .model
        .as_ref()
        .ok_or(WorkloadGrantError::ReleaseRuleMissing)?;
    if !facts.release.file_import_rules.is_empty()
        || model.destination.file_import_rules.is_set()
        || model.destination.id != binding.api_destination_id
        || model.destination.upstream != binding.upstream
        || !matches!(&model.destination.authentication, Some(catalog::api_destination::Authentication::CredentialRole(selected)) if selected.as_ref() == role)
        || model.role.role.as_option() != Some(role)
        || model.role.kind.as_known() != Some(catalog::CredentialRoleKind::OauthTokenSet)
        || model.role.authentication_method.as_known() != Some(catalog::AuthenticationMethod::OauthAuthorizationCode)
        || model.injection.role.as_option() != Some(role)
        || !matches!(
            model.injection.placement,
            Some(catalog::credential_injection::Placement::Bearer(_))
        )
    {
        return Err(WorkloadGrantError::BindingMismatch);
    }
    let rules = &permit
        .ceiling
        .as_ref()
        .and_then(|ceiling| ceiling.http_requests.as_option())
        .ok_or(WorkloadGrantError::PermitCeilingModeMissing)?
        .rules;
    if !valid_model_permit_ceiling(permit.ceiling.as_ref())
        || rules[0].host != binding.upstream
        || !rules.iter().all(|rule| model.restrictions.rules.contains(rule))
    {
        return Err(WorkloadGrantError::ReleaseRuleInvalid);
    }
    Ok(rules.clone())
}

// The wire type uses path_prefix. For this profile each entry authorizes a
// single literal endpoint. Responses and Messages require separate grants.
pub fn valid_model_permit_ceiling(ceiling: Option<&ConnectionCeiling>) -> bool {
    let Some(ceiling) = ceiling else { return false };
    ceiling.mcp_tools.is_empty()
        && ceiling
            .http_requests
            .as_option()
            .is_some_and(|requests| valid_model_rules(&requests.rules))
}

fn valid_model_rules(rules: &[types::HttpRequestRule]) -> bool {
    !rules.is_empty()
        && rules.len() <= 2
        && rules.iter().all(|rule| {
            rule.host == rules[0].host
                && rule
                    .host
                    .as_option()
                    .is_some_and(|host| !host.host.is_empty() && host.port > 0)
                && rule.methods.len() == 1
                && match (rule.methods[0].as_known(), rule.path_prefix.as_str()) {
                    (Some(types::HttpMethod::Post), "/v1/messages" | "/v1/messages/count_tokens") => true,
                    (Some(types::HttpMethod::Post), "/v1/responses") | (Some(types::HttpMethod::Get), "/v1/models") => {
                        rules.len() == 1
                    }
                    (Some(types::HttpMethod::Get), "/api/v1/key") => {
                        rules.len() == 1 && rule.host.host == "openrouter.ai" && rule.host.port == 443
                    }
                    _ => false,
                }
        })
        && (rules.len() == 1 || rules[0] != rules[1])
}

/// Check the immutable shape of a model workload grant. Consumers must also
/// authenticate the holder, check expiry, and re-read live authorization.
pub fn valid_model_grant_terms(terms: &v1::ConnectionGrantTerms) -> bool {
    let Some(holder) = workload_holder(terms) else {
        return false;
    };
    let Some(principal) = holder.principal.as_option() else {
        return false;
    };
    let Some(binding) = terms.proxy_binding.as_option() else {
        return false;
    };
    let Some(permit) = terms.admitting_permit_ref.as_option() else {
        return false;
    };
    let Some(connection) = terms.connection_ref.as_option() else {
        return false;
    };
    principal.role.as_known() == Some(WorkloadRole::LlmGateway)
        && !principal.spiffe_id.is_empty()
        && !principal.tenant.is_empty()
        && !principal.project.is_empty()
        && principal.project == terms.resource_parent.project_id.value
        && principal.application_id.is_none()
        && holder.purpose.as_known() == Some(WorkloadPurpose::ModelInference)
        && holder.provider_account.is_unset()
        && terms.mode.as_known() == Some(ConnectionUseMode::HttpProxy)
        && terms.audience.as_known() == Some(v1::ConnectionGrantAudience::HttpProxy)
        && terms.mcp_binding.is_unset()
        && terms.authorization_generation > 0
        && terms.expires_at.is_set()
        && terms.resource_parent == connection.resource_parent
        && terms
            .resource_parent
            .project_id
            .as_option()
            .is_some_and(|id| !id.value.is_empty())
        && connection
            .connection_id
            .as_option()
            .is_some_and(|id| !id.value.is_empty())
        && terms
            .confirmation_key_thumbprint
            .as_option()
            .is_some_and(|key| key.algorithm == "sha256" && key.value.len() == 32)
        && permit.kind.as_known() == Some(PolicyRuleKind::ConnectionPermission)
        && permit.stream_revision > 0
        && matches!(permit.subject.subject.as_ref(), Some(policy_subject::Subject::Workload(role)) if role.as_known() == Some(WorkloadRole::LlmGateway))
        && binding.transport_profile.as_known() == Some(types::HttpTransportProfile::ModelSseHttpsV1)
        && binding
            .credential_role
            .as_option()
            .is_some_and(|role| !role.value.is_empty())
        && binding.binding_id.as_option().is_some_and(|id| !id.value.is_empty())
        && binding
            .api_destination_id
            .as_option()
            .is_some_and(|id| !id.value.is_empty())
        && !binding.relay_origin.is_empty()
        && binding
            .upstream
            .as_option()
            .is_some_and(|host| !host.host.is_empty() && host.port > 0)
        && terms
            .authority_ceiling
            .http_requests
            .as_option()
            .is_some_and(|requests| valid_model_rules(&requests.rules) && requests.rules[0].host == binding.upstream)
}
