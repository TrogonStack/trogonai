//! Typed errors for AS request verification and token minting, per "AS
//! Token Endpoint" (#as-token-endpoint), "Auth Token Verification"
//! (#auth-token-verification), and "Upstream Token Verification"
//! (#upstream-token-verification). Mapped to wire error codes in
//! [`crate::http`] via "Token Endpoint Error Codes".

use trogon_aauth_verify::TokenError;
use trogon_aauth_verify::delegation::DelegationError;

use crate::subagent::ParentAgentError;
use crate::trust::TrustRegistryError;

/// Failures while verifying a PS-to-AS token request before policy runs.
#[derive(Debug, thiserror::Error)]
pub enum RequestVerificationError {
    /// The requesting PS is not a trusted issuer, per "PS-AS Federation":
    /// the AS "discovers the AS's metadata ... and calls the AS's
    /// token_endpoint" only after establishing trust; an unrecognized PS
    /// must be rejected.
    #[error("untrusted PS: {0}")]
    UntrustedPs(#[source] TrustRegistryError),
    /// "PS-to-AS Token Request": the resource token's `aud` MUST identify
    /// this AS. Enforced by `TokenVerifier::verify_resource`'s `aud`
    /// binding, so a mismatch surfaces here rather than as a distinct
    /// variant.
    #[error("invalid resource_token: {0}")]
    ResourceToken(#[source] TokenError),
    #[error("invalid agent_token: {0}")]
    AgentToken(#[source] TokenError),
    #[error("invalid subagent_token: {0}")]
    SubagentToken(#[source] TokenError),
    /// Reading `parent_agent` back off an already-verified `aa-agent+jwt`
    /// payload failed; see [`crate::subagent`] for why this is a separate
    /// decode step from `verify_agent`.
    #[error("could not read parent_agent claim: {0}")]
    MalformedParentAgentClaim(#[source] ParentAgentError),
    /// "PS-to-AS Token Request": for a sub-agent request, `subagent_token`'s
    /// `parent_agent` MUST match `agent_token`'s subject.
    #[error("subagent_token parent_agent ({parent_agent}) does not match agent_token subject ({agent_token_sub})")]
    SubagentParentMismatch {
        parent_agent: String,
        agent_token_sub: String,
    },
    /// "Parent-Mediated Authorization": `resource_token.agent_jkt` MUST match
    /// the *subagent* token's `cnf.jwk`, not the signing (parent) key, when a
    /// `subagent_token` is present.
    #[error("resource_token agent_jkt does not match subagent_token cnf.jwk")]
    ResourceTokenSubagentKeyMismatch,
    /// "Parent-Mediated Authorization": for a sub-agent request the resource
    /// token's `agent` must name the sub-agent; a key match alone must not
    /// bind a challenge issued to a different agent.
    #[error("resource_token agent does not name the sub-agent")]
    ResourceTokenSubagentIdentifierMismatch,
    /// "Parent-Mediated Authorization": when no `subagent_token` is present,
    /// `resource_token.agent_jkt` MUST match the requesting agent's `cnf.jwk`.
    #[error("resource_token agent_jkt does not match agent_token cnf.jwk")]
    ResourceTokenAgentKeyMismatch,
    /// "Resource Token Verification": `agent` must name the presenting
    /// agent; a token whose `agent` and `agent_jkt` disagree must not
    /// verify just because the key matches.
    #[error("resource_token agent does not name the presenting agent")]
    ResourceTokenAgentIdentifierMismatch,
    /// "Parent-Mediated Authorization": a `subagent_token` must carry
    /// `parent_agent`; one without it is not a sub-agent token.
    #[error("subagent_token carries no parent_agent")]
    SubagentTokenWithoutParentAgent,
    /// "Single-Level Depth": a request signed by a sub-agent's own token
    /// (`agent_token` carries `parent_agent`) must be rejected -- only the
    /// parent may request authorization.
    #[error("agent_token is a sub-agent token; sub-agents must not request authorization directly")]
    AgentTokenIsSubagent,
    #[error("invalid upstream_token: {0}")]
    UpstreamToken(#[source] TokenError),
    /// "Upstream Token Verification" step 2: `iss` must be a trusted issuer.
    #[error("upstream_token issuer is not trusted: {0}")]
    UpstreamUntrustedIssuer(#[source] TrustRegistryError),
    /// "Delegation Chain": the chain the minted token would carry -- the
    /// intermediary nesting the upstream token's `act` -- must name valid
    /// agents and stay within the supported depth.
    #[error("upstream_token act chain cannot be extended: {0}")]
    UpstreamActChain(#[source] DelegationError),
}

/// Failures while minting an auth token, per "Auth Token Structure".
#[derive(Debug, thiserror::Error)]
pub enum MintError {
    #[error("encode: {0}")]
    Encode(#[source] jsonwebtoken::errors::Error),
    #[error("ttl overflowed i64 when added to iat ({iat} + {ttl_secs})")]
    TtlOverflow { iat: i64, ttl_secs: i64 },
    #[error("confirmation key rejected: {0}")]
    Cnf(#[from] trogon_identity_types::aauth::CnfError),
}

/// Top-level error for one AS token-endpoint evaluation, per "Token Endpoint
/// Error Codes" (#token-endpoint-error-codes).
#[derive(Debug, thiserror::Error)]
pub enum AccessServerError {
    #[error("request verification failed: {0}")]
    Verification(#[from] RequestVerificationError),
    #[error("mint failed: {0}")]
    Mint(#[from] MintError),
    #[error("policy denied: {reason}")]
    Denied { reason: String },
    #[error("no pending claims-required request for id {0}")]
    UnknownPendingRequest(String),
}

impl AccessServerError {
    /// Client-safe `detail` for the HTTP error body. The wire code already
    /// classifies the failure; the full `Display` chain of a verification or
    /// mint failure carries comparison values and backend state, such as the
    /// JWKS endpoint that failed, which the caller must not see.
    #[must_use]
    pub fn client_detail(&self) -> Option<String> {
        match self {
            Self::Verification(_) => Some("request verification failed".to_string()),
            Self::Mint(_) => None,
            Self::Denied { reason } => Some(reason.clone()),
            Self::UnknownPendingRequest(_) => Some(self.to_string()),
        }
    }
}

#[cfg(test)]
mod tests;
