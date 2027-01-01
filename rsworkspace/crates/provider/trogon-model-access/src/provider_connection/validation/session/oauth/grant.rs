//! Match a live Connector grant to the independently admitted Session plan.
//! The relay still checks permit history and release restrictions at dispatch.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use trogon_session_plan::ManagedReadyPlanIdentity;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionRef, ConnectionUseMode, HttpTransportProfile, ProxyBinding,
};
use trogonai_connections_proto::grants::state::v1alpha1::ConnectionGrant;
use trogonai_connections_proto::grants::v1alpha1::{
    ConnectionGrantAudience, ConnectionGrantLifecycle, connection_grant_terms::Holder,
};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{
    PolicyRuleKind, PolicyRuleRef, policy_subject::Subject,
};

use super::{OAuthRelay, SessionRouteError};

pub(super) fn verify(
    grant: &ConnectionGrant,
    relay: &OAuthRelay,
    binding: &ProxyBinding,
    identity: &ManagedReadyPlanIdentity,
    attempt: &str,
    generation: u64,
    expected_ref: &ConnectionRef,
) -> Result<(), SessionRouteError> {
    let reference = relay.grant_ref();
    let parent = reference
        .resource_parent
        .as_option()
        .ok_or(SessionRouteError::Credential)?;
    let terms = grant.terms.as_option().ok_or(SessionRouteError::Credential)?;
    if grant.lifecycle.as_known() != Some(ConnectionGrantLifecycle::Activated)
        || grant.revocation_reason.is_some()
        || grant.grant_id != reference.grant_id
        || grant.resource_parent.as_option() != Some(parent)
        || terms.resource_parent.as_option() != Some(parent)
        || parent
            .project_id
            .as_option()
            .is_none_or(|id| id.value != identity.project_id().value)
        || terms.connection_ref.as_option() != Some(expected_ref)
        || generation == 0
        || terms.authorization_generation != generation
        || terms.mode.as_known() != Some(ConnectionUseMode::HttpProxy)
        || terms.audience.as_known() != Some(ConnectionGrantAudience::HttpProxy)
        || terms.proxy_binding.as_option() != Some(binding)
        || binding.binding_id.as_option() != Some(relay.binding_id())
        || binding.relay_origin != relay.origin()
        || !matches!(
            binding.transport_profile.as_known(),
            Some(HttpTransportProfile::FiniteBufferedHttpsV1 | HttpTransportProfile::ModelSseHttpsV1)
        )
        || terms.mcp_binding.is_set()
        || !terms.authority_ceiling.is_set()
    {
        return Err(SessionRouteError::Credential);
    }
    let Some(Holder::SessionAttempt(holder)) = terms.holder.as_ref() else {
        return Err(SessionRouteError::Attempt);
    };
    let agent = holder
        .agent_revision_ref
        .as_option()
        .ok_or(SessionRouteError::Attempt)?;
    let plan = holder.plan_digest.as_option().ok_or(SessionRouteError::Attempt)?;
    // Session and Connector compile the same AgentRevisionRef schema into
    // separate contract bundles. Include the entire configuration reference.
    if holder
        .session_id
        .as_option()
        .is_none_or(|id| id.value != identity.session_key().session_id())
        || attempt.is_empty()
        || holder.execution_attempt_id != attempt
        || agent.encode_to_vec() != identity.agent_revision().encode_to_vec()
        || plan.algorithm != "sha256"
        || plan.value.as_slice() != identity.plan_digest()
    {
        return Err(SessionRouteError::Attempt);
    }
    let key = terms
        .confirmation_key_thumbprint
        .as_option()
        .ok_or(SessionRouteError::Credential)?;
    let permit = terms
        .admitting_permit_ref
        .as_option()
        .ok_or(SessionRouteError::Credential)?;
    let expiry = terms.expires_at.as_option().ok_or(SessionRouteError::Credential)?;
    if key.algorithm != "sha256"
        || key.value.len() != 32
        || URL_SAFE_NO_PAD.encode(&key.value) != relay.key_id()
        || !matches_expiry(expiry, relay.expires_at(), SystemTime::now())
        || !session_permit(permit, &agent.agent_id)
    {
        return Err(SessionRouteError::Credential);
    }
    Ok(())
}

fn matches_expiry(expiry: &Timestamp, expected: SystemTime, now: SystemTime) -> bool {
    let (Ok(expected), Ok(now)) = (expected.duration_since(UNIX_EPOCH), now.duration_since(UNIX_EPOCH)) else {
        return false;
    };
    // Relay proof timestamps use whole seconds. Refuse the final partial
    // second, in which the relay already considers the grant expired.
    expected.as_secs() > now.as_secs()
        && u64::try_from(expiry.seconds) == Ok(expected.as_secs())
        && u32::try_from(expiry.nanos) == Ok(expected.subsec_nanos())
}

fn session_permit(permit: &PolicyRuleRef, agent: &str) -> bool {
    if permit.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission) || permit.stream_revision == 0 {
        return false;
    }
    match permit.subject.as_option().and_then(|subject| subject.subject.as_ref()) {
        Some(Subject::AgentId(id)) => !agent.is_empty() && id.value == agent,
        Some(Subject::Node(node)) => !node.value.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
