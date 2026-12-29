//! Independent person grant for one exact Team tool-permission decision.
//!
//! [`SessionToolGrants`] only reads live authority from the protected
//! `TEAM_TOOL_GRANTS` bucket. It never writes, deletes, or consumes a grant.
//! Project administrator membership and an active managed Session remain
//! separate checks performed later by the trusted host; a grant here never
//! substitutes for either. One-use consume authority belongs to the independent
//! tool-permission Decider, not this reader: a live grant stays revocable after
//! the Person resolves it and right up to Decider execution.
//!
//! # Provisioning contract
//!
//! This reader never creates grants and never provisions the bucket. A trusted
//! host-owned publisher using [`SessionToolGrantPublisher`] must:
//!
//! 1. Create the isolated, durable `TEAM_TOOL_GRANTS` KV bucket with the same
//!    protected profile this reader refuses to open otherwise (file storage, no
//!    mirror/source/republish, no message TTL, no async persist, retained
//!    history, delete denied at the stream layer).
//! 2. Write one exact grant under a stable SHA-256 key of the
//!    [`ToolPermissionStreamId`] plus Person, lowercase hex.
//! 3. Store only the versioned JSON below. Grants carry identity and purpose
//!    only: digests replace raw arguments, no secret material, no wildcards
//!    (`*` / `>`), and no empty or control-bearing ids.
//!
//! ```json
//! {
//!   "version": 1,
//!   "tenant_id": "<tenant>",
//!   "project_id": "<project>",
//!   "team_id": "<team>",
//!   "agent_id": "<agent>",
//!   "agent_revision": 1,
//!   "managed_session_id": "<managed>",
//!   "caller_id": "<caller>",
//!   "native_session_id": "<native>",
//!   "attachment_id": "<attachment>",
//!   "reserved_turn": 1,
//!   "tool_call_id": "<tool-call>",
//!   "operation_digest": "<64-hex>",
//!   "arguments_digest": "<64-hex>",
//!   "person_id": "<person>",
//!   "purpose": "tool_decision",
//!   "expires_at": 1735689600000
//! }
//! ```
//!
//! `expires_at` is an exclusive UTC deadline in milliseconds since the Unix
//! epoch. [`SessionToolGrants::resolve`] returns a receipt for the live Put;
//! [`SessionToolGrants::require`] revalidates that same revision, bucket
//! incarnation, purpose, tenant, person, full scope, and expiry without
//! mutating the key. Host revocation deletes the live Put; retained history
//! and revision-zero CAS keep the reserved operation unique.

mod publisher;

pub use publisher::{SessionToolGrantPublisher, SessionToolGrantReceipt, TrustedSessionToolGrant};

use std::num::NonZeroU64;
use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use trogon_decider_runtime::PrincipalKind;
use trogon_team::tool_permission::{
    AgentId, AttachmentId, CallerId, ManagedSessionId, NativeSessionId, ToolCallId, ToolPermissionScope,
    ToolPermissionStreamId,
};
use trogon_team_service::{TeamCaller, TeamServiceError};
use trogonai_proto::teams::TenantId;

use crate::authority::Authority;
use crate::constants::{PURPOSE_TOOL_DECISION, TEAM_TOOL_GRANTS, TOOL_GRANT_VERSION, VALUE_LIMIT};

/// Reads live person grants that authorize one tool decision.
///
/// Opened against one tenant. Every [`Self::resolve`] and [`Self::require`] call
/// revalidates the protected bucket profile and fails closed when the grant is
/// missing, revoked, expired, malformed, scoped to a different identity, or
/// already tombstoned. Neither method writes: retained history and host revoke
/// remain the only ways a key disappears before Decider consume.
pub struct SessionToolGrants {
    tenant: TenantId,
    store: Authority,
}

/// Trusted tool-decision grant written into `TEAM_TOOL_GRANTS`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolGrantRecord {
    version: u64,
    tenant_id: String,
    project_id: String,
    team_id: String,
    agent_id: String,
    agent_revision: u64,
    managed_session_id: String,
    caller_id: String,
    native_session_id: String,
    attachment_id: String,
    reserved_turn: u64,
    tool_call_id: String,
    operation_digest: String,
    arguments_digest: String,
    person_id: String,
    purpose: String,
    /// Exclusive UTC deadline in milliseconds since the Unix epoch.
    expires_at: u64,
}

impl SessionToolGrants {
    /// Opens the native `TEAM_TOOL_GRANTS` bucket and refuses an unsafe KV profile.
    pub async fn open(js: &jetstream::Context, tenant: TenantId) -> Result<Self, TeamServiceError> {
        if tenant.value.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(Self {
            tenant,
            store: Authority::open(js, TEAM_TOOL_GRANTS).await?,
        })
    }

    /// Resolve a live `tool_decision` grant for this signed Person and exact scope.
    ///
    /// Tenant is pinned to both the opened reader and the caller's authenticated
    /// tenant, then compared to the stored record. Only [`PrincipalKind::Person`]
    /// callers succeed. Missing, revoked, expired, mismatched, or malformed
    /// grants deny access. A successful resolve returns a receipt the caller can
    /// recheck with [`Self::require`] without consuming the Put.
    pub async fn resolve(
        &self,
        caller: &TeamCaller,
        scope: &ToolPermissionScope,
    ) -> Result<SessionToolGrantReceipt, TeamServiceError> {
        let person = self.authenticated_person(caller)?;
        let _ = ToolPermissionStreamId::try_from(scope.clone()).map_err(|_| TeamServiceError::InvalidInput)?;
        if scope.tenant_id != self.tenant.value {
            return Err(TeamServiceError::Denied);
        }

        let key = grant_key(scope, person)?;
        let entry = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
        if entry.revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let record = ToolGrantRecord::parse(&entry.value)?;
        if !record.matches_scope(scope, person) || record.tenant_id != self.tenant.value {
            return Err(TeamServiceError::Denied);
        }
        if record.expires_at <= unix_now_ms()? {
            return Err(TeamServiceError::Denied);
        }

        Ok(SessionToolGrantReceipt {
            revision: entry.revision,
            bucket_created: self.bucket_created(),
            expected: record,
        })
    }

    /// Require a live `tool_decision` grant for this signed Person and exact receipt.
    ///
    /// Read-only and recheckable: revalidates the current identical revision,
    /// bucket incarnation, purpose, tenant, person, full scope, and expiry.
    /// Missing, revoked, expired, mismatched, stale, or malformed grants deny
    /// access. Never writes or deletes; host revoke and Decider consume remain
    /// independent.
    pub async fn require(
        &self,
        caller: &TeamCaller,
        receipt: &SessionToolGrantReceipt,
    ) -> Result<(), TeamServiceError> {
        receipt.expected.validate()?;
        if receipt.revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let person = self.authenticated_person(caller)?;
        if person != receipt.expected.person_id {
            return Err(TeamServiceError::Denied);
        }
        if receipt.expected.tenant_id != self.tenant.value || receipt.bucket_created != self.bucket_created() {
            return Err(TeamServiceError::Conflict);
        }

        let key = grant_key_for_record(&receipt.expected)?;
        let entry = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
        if entry.revision != receipt.revision {
            return Err(TeamServiceError::Conflict);
        }
        let record = ToolGrantRecord::parse(&entry.value)?;
        if record != receipt.expected {
            return Err(TeamServiceError::Conflict);
        }
        if record.expires_at <= unix_now_ms()? {
            return Err(TeamServiceError::Denied);
        }
        Ok(())
    }

    fn authenticated_person<'a>(&self, caller: &'a TeamCaller) -> Result<&'a str, TeamServiceError> {
        if caller.tenant() != &self.tenant {
            return Err(TeamServiceError::Denied);
        }
        if caller.principal().kind() != PrincipalKind::Person {
            return Err(TeamServiceError::Denied);
        }
        let person = caller.principal().id().as_str();
        if !exact_opaque(person) {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(person)
    }

    fn bucket_created(&self) -> String {
        self.store.bucket().stream.cached_info().created.to_string()
    }
}

impl ToolGrantRecord {
    fn from_trusted(grant: &TrustedSessionToolGrant) -> Result<Self, TeamServiceError> {
        let scope = &grant.scope;
        let record = Self {
            version: TOOL_GRANT_VERSION,
            tenant_id: scope.tenant_id.clone(),
            project_id: scope.project_id.clone(),
            team_id: scope.team_id.clone(),
            agent_id: scope.agent_id.as_str().into(),
            agent_revision: scope.agent_revision.get(),
            managed_session_id: scope.managed_session_id.as_str().into(),
            caller_id: scope.caller_id.as_str().into(),
            native_session_id: scope.native_session_id.as_str().into(),
            attachment_id: scope.attachment_id.as_str().into(),
            reserved_turn: scope.reserved_turn.get(),
            tool_call_id: scope.tool_call_id.as_str().into(),
            operation_digest: digest_hex(&scope.operation_digest),
            arguments_digest: digest_hex(&scope.arguments_digest),
            person_id: grant.person_id.clone(),
            purpose: PURPOSE_TOOL_DECISION.into(),
            expires_at: grant.expires_at,
        };
        record.validate()?;
        Ok(record)
    }

    fn parse(bytes: &[u8]) -> Result<Self, TeamServiceError> {
        if bytes.len() > VALUE_LIMIT || bytes.trim_ascii_start().first() != Some(&b'{') {
            return Err(TeamServiceError::InvalidInput);
        }
        let record: Self = serde_json::from_slice(bytes).map_err(|_| TeamServiceError::InvalidInput)?;
        record.validate()?;
        Ok(record)
    }

    fn encode(&self) -> Result<Vec<u8>, TeamServiceError> {
        serde_json::to_vec(self).map_err(|_| TeamServiceError::Unavailable)
    }

    fn validate(&self) -> Result<(), TeamServiceError> {
        if self.version != TOOL_GRANT_VERSION
            || self.purpose != PURPOSE_TOOL_DECISION
            || self.expires_at == 0
            || self.agent_revision == 0
            || self.reserved_turn == 0
            || !is_sha256_hex(&self.operation_digest)
            || !is_sha256_hex(&self.arguments_digest)
            || !exact_id(&self.tenant_id)
            || !exact_id(&self.project_id)
            || !exact_id(&self.team_id)
            || !exact_opaque(&self.agent_id)
            || !exact_opaque(&self.managed_session_id)
            || !exact_opaque(&self.caller_id)
            || !exact_opaque(&self.native_session_id)
            || !exact_opaque(&self.attachment_id)
            || !exact_opaque(&self.tool_call_id)
            || !exact_opaque(&self.person_id)
        {
            return Err(TeamServiceError::InvalidInput);
        }
        // Reject records that cannot form a stable stream identity.
        let _ = stream_id_for_record(self)?;
        Ok(())
    }

    fn matches_scope(&self, scope: &ToolPermissionScope, person: &str) -> bool {
        self.version == TOOL_GRANT_VERSION
            && self.purpose == PURPOSE_TOOL_DECISION
            && self.tenant_id == scope.tenant_id
            && self.project_id == scope.project_id
            && self.team_id == scope.team_id
            && self.agent_id == scope.agent_id.as_str()
            && self.agent_revision == scope.agent_revision.get()
            && self.managed_session_id == scope.managed_session_id.as_str()
            && self.caller_id == scope.caller_id.as_str()
            && self.native_session_id == scope.native_session_id.as_str()
            && self.attachment_id == scope.attachment_id.as_str()
            && self.reserved_turn == scope.reserved_turn.get()
            && self.tool_call_id == scope.tool_call_id.as_str()
            && self.operation_digest == digest_hex(&scope.operation_digest)
            && self.arguments_digest == digest_hex(&scope.arguments_digest)
            && self.person_id == person
    }
}

/// Stable bounded KV key: SHA-256 of the stream identity and Person.
pub(crate) fn grant_key(scope: &ToolPermissionScope, person: &str) -> Result<String, TeamServiceError> {
    let stream = ToolPermissionStreamId::try_from(scope.clone()).map_err(|_| TeamServiceError::InvalidInput)?;
    Ok(hash_key(stream.as_ref(), person))
}

fn grant_key_for_record(record: &ToolGrantRecord) -> Result<String, TeamServiceError> {
    let stream = stream_id_for_record(record)?;
    Ok(hash_key(stream.as_ref(), &record.person_id))
}

fn stream_id_for_record(record: &ToolGrantRecord) -> Result<ToolPermissionStreamId, TeamServiceError> {
    let scope = scope_from_record(record)?;
    ToolPermissionStreamId::try_from(scope).map_err(|_| TeamServiceError::InvalidInput)
}

fn scope_from_record(record: &ToolGrantRecord) -> Result<ToolPermissionScope, TeamServiceError> {
    Ok(ToolPermissionScope {
        tenant_id: record.tenant_id.clone(),
        project_id: record.project_id.clone(),
        team_id: record.team_id.clone(),
        agent_id: AgentId::new(&record.agent_id).map_err(|_| TeamServiceError::InvalidInput)?,
        agent_revision: NonZeroU64::new(record.agent_revision).ok_or(TeamServiceError::InvalidInput)?,
        managed_session_id: ManagedSessionId::new(&record.managed_session_id)
            .map_err(|_| TeamServiceError::InvalidInput)?,
        caller_id: CallerId::new(&record.caller_id).map_err(|_| TeamServiceError::InvalidInput)?,
        native_session_id: NativeSessionId::new(&record.native_session_id)
            .map_err(|_| TeamServiceError::InvalidInput)?,
        attachment_id: AttachmentId::new(&record.attachment_id).map_err(|_| TeamServiceError::InvalidInput)?,
        reserved_turn: NonZeroU64::new(record.reserved_turn).ok_or(TeamServiceError::InvalidInput)?,
        tool_call_id: ToolCallId::new(&record.tool_call_id).map_err(|_| TeamServiceError::InvalidInput)?,
        operation_digest: parse_digest(&record.operation_digest)?,
        arguments_digest: parse_digest(&record.arguments_digest)?,
    })
}

fn hash_key(stream: &str, person: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(stream.as_bytes());
    hasher.update([0]);
    hasher.update(person.as_bytes());
    hex::encode(hasher.finalize())
}

fn digest_hex(digest: &[u8; 32]) -> String {
    hex::encode(digest)
}

fn parse_digest(value: &str) -> Result<[u8; 32], TeamServiceError> {
    if !is_sha256_hex(value) {
        return Err(TeamServiceError::InvalidInput);
    }
    let bytes = hex::decode(value).map_err(|_| TeamServiceError::InvalidInput)?;
    <[u8; 32]>::try_from(bytes).map_err(|_| TeamServiceError::InvalidInput)
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn unix_now_ms() -> Result<u64, TeamServiceError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| TeamServiceError::Unavailable)
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).map_err(|_| TeamServiceError::Unavailable))
}

/// Exact tenant/project/team selectors. Empty, control, and NATS wildcard tokens are refused.
fn exact_id(value: &str) -> bool {
    value.len() <= 128
        && !value.is_empty()
        && value.trim() == value
        && !value.contains(['*', '>'])
        && !value.chars().any(char::is_control)
}

/// Exact opaque Actor and call identifiers. Empty, control, and NATS wildcards are refused.
fn exact_opaque(value: &str) -> bool {
    value.len() <= 1024
        && !value.is_empty()
        && value.trim() == value
        && !value.contains(['*', '>'])
        && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests;
