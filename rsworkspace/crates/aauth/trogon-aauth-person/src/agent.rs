//! Verifies the inbound token-endpoint request per "Agent Token Request"
//! (#agent-token-request) and "Resource Challenge Verification"
//! (#resource-challenge-verification), before person-policy runs.
//!
//! HTTP Message Signature verification of the outer request (RFC 9421,
//! `Signature-Key` / `Signature-Input` / `Signature`) is a transport concern
//! left to [`crate::http`] and not implemented by this crate yet -- see the
//! crate-level docs' "Deviations" note. This module verifies the JWTs carried
//! in the request body and the trust/binding relationships between them.

use trogon_aauth_verify::delegation::verify_extended_act_chain;
use trogon_aauth_verify::{JwksResolver, TimeSource, TokenError, TokenVerifier, VerifiedAuth};
use trogon_identity_types::aauth::person_server::TokenRequest;
use trogon_identity_types::aauth::{AgentClaims, ResourceClaims};

use crate::error::RequestVerificationError;
use crate::mint::{AuthTokenTtl, BindingAgent};
use crate::subagent::parent_agent_of;

/// Everything verified out of one [`TokenRequest`], before policy runs.
#[derive(Debug)]
pub struct VerifiedRequest {
    pub resource_claims: ResourceClaims,
    pub agent_claims: AgentClaims,
    pub subagent_claims: Option<AgentClaims>,
    pub upstream: Option<VerifiedAuth>,
    pub binding: BindingAgent,
    pub justification: Option<String>,
}

impl VerifiedRequest {
    pub(crate) fn auth_token_ttl(
        &self,
        now: i64,
        maximum: AuthTokenTtl,
    ) -> Result<AuthTokenTtl, RequestVerificationError> {
        let mut ttl = maximum
            .bounded_by(now, self.agent_claims.exp)
            .map_err(RequestVerificationError::AgentToken)?;
        if self.resource_claims.exp <= now {
            return Err(RequestVerificationError::ResourceToken(TokenError::Expired));
        }
        if let Some(subagent) = &self.subagent_claims {
            ttl = ttl
                .bounded_by(now, subagent.exp)
                .map_err(RequestVerificationError::SubagentToken)?;
        }
        if let Some(upstream) = &self.upstream {
            ttl = ttl
                .bounded_by(now, upstream.claims.exp)
                .map_err(RequestVerificationError::UpstreamToken)?;
        }
        Ok(ttl)
    }
}

/// Verifies an agent's token request against this Person Server's own
/// issuer identity (`ps_iss`), per "PS Response" (three-party mode: the
/// resource token's `aud` must identify this PS).
pub async fn verify_request<R, C>(
    verifier: &TokenVerifier<R, C>,
    ps_iss: &str,
    agent_token: &str,
    req: &TokenRequest,
) -> Result<VerifiedRequest, RequestVerificationError>
where
    R: JwksResolver,
    C: TimeSource,
{
    // `aud` binding against `ps_iss` is enforced by
    // `TokenVerifier::verify_resource` (via `decode_with_jwks`) before this
    // point; a mismatch surfaces as `RequestVerificationError::ResourceToken`.
    let resource = verifier
        .verify_resource(&req.resource_token, ps_iss)
        .await
        .map_err(RequestVerificationError::ResourceToken)?;

    let agent = verifier
        .verify_agent(agent_token)
        .await
        .map_err(RequestVerificationError::AgentToken)?;
    if parent_agent_of(agent_token)
        .map_err(RequestVerificationError::ParentAgentDecode)?
        .is_some()
    {
        return Err(RequestVerificationError::AgentTokenIsSubagent);
    }

    let subagent = match &req.subagent_token {
        Some(sat) => {
            let verified = verifier
                .verify_agent(sat)
                .await
                .map_err(RequestVerificationError::SubagentToken)?;
            let parent_agent = parent_agent_of(sat)
                .map_err(RequestVerificationError::ParentAgentDecode)?
                .ok_or(RequestVerificationError::SubagentTokenWithoutParentAgent)?;
            if parent_agent != agent.claims.sub {
                return Err(RequestVerificationError::SubagentParentMismatch {
                    parent_agent,
                    signing_agent: agent.claims.sub.clone(),
                });
            }
            if resource.claims.agent != verified.claims.sub {
                return Err(RequestVerificationError::ResourceTokenSubagentIdentifierMismatch);
            }
            Some(verified)
        }
        None => None,
    };

    let binding = match &subagent {
        Some(sub) => {
            if resource.claims.agent_jkt != sub.jkt {
                return Err(RequestVerificationError::ResourceTokenSubagentKeyMismatch);
            }
            BindingAgent {
                agent: sub.claims.sub.clone(),
                agent_jkt: sub.jkt.clone(),
            }
        }
        None => {
            if resource.claims.agent != agent.claims.sub {
                return Err(RequestVerificationError::ResourceTokenAgentIdentifierMismatch);
            }
            if resource.claims.agent_jkt != agent.jkt {
                return Err(RequestVerificationError::ResourceTokenAgentKeyMismatch);
            }
            BindingAgent {
                agent: agent.claims.sub.clone(),
                agent_jkt: agent.jkt.clone(),
            }
        }
    };

    let upstream = match &req.upstream_token {
        Some(ut) => Some(verify_upstream(verifier, &agent.claims, ut).await?),
        None => None,
    };

    Ok(VerifiedRequest {
        resource_claims: resource.claims,
        agent_claims: agent.claims,
        subagent_claims: subagent.map(|s| s.claims),
        upstream,
        binding,
        justification: req.justification.clone(),
    })
}

/// "Upstream Token Verification" (#upstream-token-verification): the
/// upstream token's `aud` must equal the `iss` of the intermediary's own
/// agent token, binding the delegated grant to the specific hop that
/// presented it.
async fn verify_upstream<R, C>(
    verifier: &TokenVerifier<R, C>,
    intermediary_agent: &AgentClaims,
    upstream_token: &str,
) -> Result<VerifiedAuth, RequestVerificationError>
where
    R: JwksResolver,
    C: TimeSource,
{
    // `aud` binding against `intermediary_agent.iss` is enforced by
    // `TokenVerifier::verify_auth` before this point; a mismatch surfaces as
    // `RequestVerificationError::UpstreamToken`.
    let upstream = verifier
        .verify_auth(upstream_token, &intermediary_agent.iss)
        .await
        .map_err(RequestVerificationError::UpstreamToken)?;

    // Step 4 nests the upstream `act` under the intermediary and signs it, so
    // check the chain as it will be minted, not only as it arrived.
    verify_extended_act_chain(&intermediary_agent.sub, upstream.claims.act.as_ref())
        .map_err(RequestVerificationError::UpstreamActChain)?;

    Ok(upstream)
}

#[cfg(test)]
mod tests;
