//! Typed errors for the Person Server, mapped to draft wire error codes at the
//! HTTP boundary (`crate::http`). See "Token Endpoint Error Codes"
//! (#token-endpoint-error-codes), "Polling Error Codes" (#polling-error-codes),
//! "Interaction Endpoint Errors" (#interaction-endpoint-errors), and "Mission
//! Status Errors" (#mission-status-errors).

use trogon_aauth_verify::TokenError;
use trogon_aauth_verify::delegation::DelegationError;
use trogon_identity_types::aauth::error::{InteractionEndpointError, MissionStatus, PollingError, TokenEndpointError};

/// Failures verifying the inbound token-endpoint request before policy runs,
/// per "Agent Token Request" and "Resource Challenge Verification"
/// (#resource-challenge-verification).
#[derive(Debug, thiserror::Error)]
pub enum RequestVerificationError {
    #[error("invalid agent token: {0}")]
    AgentToken(#[source] TokenError),
    #[error("invalid resource token: {0}")]
    ResourceToken(#[source] TokenError),
    #[error("invalid subagent token: {0}")]
    SubagentToken(#[source] TokenError),
    /// "Upstream Token Verification" step 3's `aud` binding against the
    /// intermediary agent token's `iss` is enforced by
    /// `TokenVerifier::verify_auth`, so a mismatch surfaces here rather than
    /// as a distinct variant.
    #[error("invalid upstream token: {0}")]
    UpstreamToken(#[source] TokenError),
    /// "Delegation Chain": the chain the minted token would carry -- the
    /// intermediary nesting the upstream token's `act` -- must name valid
    /// agents and stay within the supported depth.
    #[error("upstream token act chain cannot be extended: {0}")]
    UpstreamActChain(#[source] DelegationError),
    /// "PS Response": three-party mode requires the resource token's `aud`
    /// to identify this PS.
    #[error("resource_token aud does not identify this PS (expected {expected}, got {actual})")]
    ResourceTokenWrongAudience { expected: String, actual: String },
    /// "Resource Token Verification" step 6 (direct case): `agent_jkt` must
    /// match the presenting agent's confirmation key.
    #[error("resource_token agent_jkt does not match the presenting agent's cnf.jwk")]
    ResourceTokenAgentKeyMismatch,
    #[error("resource_token agent does not name the presenting agent")]
    ResourceTokenAgentIdentifierMismatch,
    /// "Parent-Mediated Authorization" step 3: for a sub-agent request,
    /// `resource_token.agent_jkt` must match the *subagent* token's `cnf.jwk`.
    #[error("resource_token agent_jkt does not match subagent_token cnf.jwk")]
    ResourceTokenSubagentKeyMismatch,
    /// "Parent-Mediated Authorization" step 3: `resource_token.agent` must
    /// name the sub-agent, not the parent.
    #[error("resource_token agent does not name the sub-agent")]
    ResourceTokenSubagentIdentifierMismatch,
    /// "Parent-Mediated Authorization": a `subagent_token` must carry
    /// `parent_agent`; one without it is not a sub-agent token.
    #[error("subagent_token carries no parent_agent")]
    SubagentTokenWithoutParentAgent,
    /// "Single-Level Depth": a sub-agent's own token must not sign a token
    /// request directly.
    #[error("agent_token is a sub-agent token; sub-agents must not request authorization directly")]
    AgentTokenIsSubagent,
    /// The `parent_agent` claim could not be decoded from a
    /// signature-verified token. Failing closed: an undecodable payload
    /// must not pass as a primary agent token.
    #[error("parent_agent claim could not be decoded: {0}")]
    ParentAgentDecode(#[source] crate::subagent::ParentAgentError),
    /// "Parent-Mediated Authorization" step 3: `subagent_token.parent_agent`
    /// must name the signing (parent) agent.
    #[error("subagent_token parent_agent ({parent_agent}) does not match signing agent ({signing_agent})")]
    SubagentParentMismatch {
        parent_agent: String,
        signing_agent: String,
    },
    /// The HTTP request did not carry a `Signature-Key` presenting an agent
    /// token, per "Agent Token Request".
    #[error("missing Signature-Key agent token presentation")]
    MissingSignatureKey,
}

/// Failures minting an `aa-auth+jwt`, per "Auth Token Structure" (#auth-tokens).
#[derive(Debug, thiserror::Error)]
pub enum MintError {
    #[error("encode: {0}")]
    Encode(#[source] jsonwebtoken::errors::Error),
    #[error("ttl overflowed i64 when added to iat ({iat} + {ttl_secs})")]
    TtlOverflow { iat: i64, ttl_secs: i64 },
    #[error("confirmation key rejected: {0}")]
    Cnf(#[from] trogon_identity_types::aauth::CnfError),
}

/// Failures operating on a pending request, per "Clarification Chat" and
/// "Deferred Responses" (#deferred-responses).
#[derive(Debug, thiserror::Error)]
pub enum PendingRequestError {
    #[error("no pending request for id {0}")]
    NotFound(crate::pending::PendingId),
    /// "Cancel Request": subsequent requests to a canceled pending URL return
    /// `410 Gone`.
    #[error("pending request {0} is gone (canceled or already resolved)")]
    Gone(crate::pending::PendingId),
    /// "Clarification Limits": PSes SHOULD enforce a maximum round count.
    #[error("clarification round limit ({limit}) exceeded for pending request {0}", limit = .1)]
    ClarificationLimitExceeded(crate::pending::PendingId, u32),
    /// "Updated Request": the new resource token MUST have the same `iss`,
    /// `agent`, and `agent_jkt` as the original.
    #[error("updated_request resource_token does not match original iss/agent/agent_jkt")]
    UpdatedRequestIdentityMismatch,
    #[error("request verification failed: {0}")]
    Verification(#[from] RequestVerificationError),
    #[error("mint failed: {0}")]
    Mint(#[from] MintError),
}

/// Top-level Person Server error for one token-endpoint evaluation, mapped to
/// [`TokenEndpointError`] at the HTTP boundary.
#[derive(Debug, thiserror::Error)]
pub enum PersonServerError {
    #[error("request verification failed: {0}")]
    Verification(#[from] RequestVerificationError),
    #[error("mint failed: {0}")]
    Mint(#[from] MintError),
    #[error("pending request error: {0}")]
    Pending(#[from] PendingRequestError),
    /// "Token Endpoint Error Codes": `user_unreachable` is terminal -- no
    /// channel to reach the user and the agent lacks the `interaction`
    /// capability.
    #[error("no channel to reach the user and agent lacks interaction capability")]
    UserUnreachable,
    /// "Mission Status Errors": the referenced mission is no longer active.
    #[error("mission {0} is not active (status: {1:?})")]
    MissionNotActive(crate::mission::MissionId, MissionStatus),
    #[error("mission {0} not found")]
    MissionNotFound(crate::mission::MissionId),
    #[error("interaction relay error: {0}")]
    Interaction(#[from] InteractionRelayError),
    /// Person policy denied the request outright, per "PS Response".
    #[error("denied: {0}")]
    Denied(String),
    /// A `PersonStateStore` operation failed. Distinct from a missing
    /// pending entry so persistence outages surface as `server_error`
    /// rather than a not-found.
    #[error("state store failure: {0}")]
    Store(#[from] crate::store::StoreError),
    /// The person policy engine itself failed (not a deny) -- surfaced as
    /// `server_error` so policy outages don't read as missing requests.
    #[error("policy engine failure: {0}")]
    Policy(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The mission blob could not be serialized for byte-exact persistence.
    #[error("mission blob serialization failed: {0}")]
    MissionSerialization(#[source] serde_json::Error),
    /// The mission blob failed domain validation at the approval boundary.
    #[error("mission blob failed validation: {0}")]
    MissionValidation(#[from] crate::mission::MissionValidationError),
}

/// Failures relaying an interaction to the user, per "Interaction Endpoint"
/// (#interaction-endpoint) and "Interaction Endpoint Errors".
#[derive(Debug, thiserror::Error)]
pub enum InteractionRelayError {
    /// "Interaction Endpoint Errors": non-terminal, the PS has no channel
    /// available right now; the agent falls back to directing the user itself.
    #[error("no channel available to relay this interaction")]
    Unavailable,
    /// Terminal: the PS cannot reach the user and the agent does not declare
    /// the `interaction` capability.
    #[error("user unreachable and agent lacks interaction capability")]
    UserUnreachable,
}

impl PersonServerError {
    /// Maps this error to the draft's `error` wire code where a direct
    /// mapping exists. The draft's error tables are not exhaustive over every
    /// internal failure mode this crate can produce, so callers needing a
    /// wire response for a variant with no direct mapping should treat `None`
    /// as `server_error` per "Token Endpoint Error Codes".
    #[must_use]
    pub fn token_endpoint_code(&self) -> TokenEndpointError {
        match self {
            PersonServerError::Verification(RequestVerificationError::AgentToken(_))
            | PersonServerError::Verification(RequestVerificationError::ParentAgentDecode(_))
            | PersonServerError::Verification(RequestVerificationError::SubagentToken(_))
            | PersonServerError::Verification(RequestVerificationError::AgentTokenIsSubagent)
            | PersonServerError::Verification(RequestVerificationError::SubagentTokenWithoutParentAgent)
            | PersonServerError::Verification(RequestVerificationError::SubagentParentMismatch { .. })
            | PersonServerError::Verification(RequestVerificationError::MissingSignatureKey) => {
                TokenEndpointError::InvalidAgentToken
            }
            PersonServerError::Verification(RequestVerificationError::ResourceToken(TokenError::Expired)) => {
                TokenEndpointError::ExpiredResourceToken
            }
            PersonServerError::Verification(RequestVerificationError::ResourceToken(_))
            | PersonServerError::Verification(RequestVerificationError::ResourceTokenWrongAudience { .. })
            | PersonServerError::Verification(RequestVerificationError::ResourceTokenAgentKeyMismatch)
            | PersonServerError::Verification(RequestVerificationError::ResourceTokenAgentIdentifierMismatch)
            | PersonServerError::Verification(RequestVerificationError::ResourceTokenSubagentKeyMismatch)
            | PersonServerError::Verification(RequestVerificationError::ResourceTokenSubagentIdentifierMismatch) => {
                TokenEndpointError::InvalidResourceToken
            }
            PersonServerError::Verification(RequestVerificationError::UpstreamToken(_))
            | PersonServerError::Verification(RequestVerificationError::UpstreamActChain(_)) => {
                TokenEndpointError::InvalidRequest
            }
            // A missing or terminated mission is a caller-correctable request
            // fault (wrong/stale mission ref), not a persistence failure, so
            // it maps to a 4xx rather than the server_error catch-all.
            PersonServerError::MissionNotFound(_) | PersonServerError::MissionNotActive(_, _) => {
                TokenEndpointError::InvalidRequest
            }
            PersonServerError::UserUnreachable
            | PersonServerError::Interaction(InteractionRelayError::UserUnreachable) => {
                TokenEndpointError::UserUnreachable
            }
            _ => TokenEndpointError::ServerError,
        }
    }

    /// HTTP status for this error. For [`PersonServerError::Denied`] this
    /// follows "Polling Error Codes" `denied` (403) since a synchronous
    /// person-policy denial is the same outcome a poller sees for a denied
    /// pending request, per "PS Response": "The agent MUST NOT proceed."
    /// All other variants map through [`Self::token_endpoint_code`] per
    /// "Token Endpoint Error Codes", which defines no status table beyond
    /// the per-code status column mirrored here.
    #[must_use]
    pub fn http_status(&self) -> u16 {
        if matches!(self, PersonServerError::Denied(_)) {
            return 403;
        }
        match self.token_endpoint_code() {
            TokenEndpointError::InvalidRequest
            | TokenEndpointError::InvalidAgentToken
            | TokenEndpointError::ExpiredAgentToken
            | TokenEndpointError::InvalidResourceToken
            | TokenEndpointError::ExpiredResourceToken => 400,
            TokenEndpointError::UserUnreachable => 403,
            TokenEndpointError::ServerError => 500,
        }
    }

    /// Client-safe `detail` for the HTTP error body. The wire code already
    /// classifies the failure; forwarding the full `Display` chain for
    /// verification or internal failures would leak expected/actual
    /// comparison values and backend state to the caller.
    #[must_use]
    pub fn client_detail(&self) -> Option<String> {
        match self {
            PersonServerError::Verification(_) | PersonServerError::Pending(PendingRequestError::Verification(_)) => {
                Some("request verification failed".to_string())
            }
            PersonServerError::Pending(
                e @ (PendingRequestError::NotFound(_)
                | PendingRequestError::Gone(_)
                | PendingRequestError::ClarificationLimitExceeded(_, _)
                | PendingRequestError::UpdatedRequestIdentityMismatch),
            ) => Some(e.to_string()),
            PersonServerError::Mint(_)
            | PersonServerError::Pending(PendingRequestError::Mint(_))
            | PersonServerError::Store(_)
            | PersonServerError::Policy(_)
            | PersonServerError::MissionSerialization(_) => None,
            PersonServerError::MissionValidation(e) => Some(e.to_string()),
            PersonServerError::UserUnreachable
            | PersonServerError::MissionNotActive(_, _)
            | PersonServerError::MissionNotFound(_)
            | PersonServerError::Interaction(_)
            | PersonServerError::Denied(_) => Some(self.to_string()),
        }
    }

    /// Wire `error` code for this error's JSON body. [`Self::token_endpoint_code`]
    /// only covers the "Token Endpoint Error Codes" table; [`PersonServerError::Denied`]
    /// uses the "Polling Error Codes" `denied` code instead since it is not a
    /// member of that table.
    #[must_use]
    pub fn wire_code(&self) -> String {
        match self {
            PersonServerError::Denied(_) => "denied".to_string(),
            other => serde_json::to_value(other.token_endpoint_code())
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "server_error".to_string()),
        }
    }
}

/// Maps a [`PollingError`] to its HTTP status per "Polling Error Codes".
#[must_use]
pub fn polling_error_status(err: &PollingError) -> u16 {
    match err {
        PollingError::Denied | PollingError::Abandoned => 403,
        PollingError::Expired => 408,
        PollingError::InvalidCode => 410,
        PollingError::SlowDown => 429,
        PollingError::ServerError => 500,
    }
}

/// Maps an [`InteractionEndpointError`] to its HTTP status per "Interaction
/// Endpoint Errors".
#[must_use]
pub fn interaction_endpoint_error_status(err: &InteractionEndpointError) -> u16 {
    match err {
        InteractionEndpointError::InteractionUnavailable => 424,
    }
}

#[cfg(test)]
mod tests;
