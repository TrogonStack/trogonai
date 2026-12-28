use super::PendingRoleError;
use super::constants::{DIGEST_LEN, MAX_CAPABILITIES, MAX_CAPABILITY_LEN, MAX_ID_LEN, MAX_REF_LEN, MAX_TTL_MS};

/// Stable identity of one pending private-role request inside a tenant.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PendingRoleKey {
    pub project_id: String,
    pub team_id: String,
    pub sender_peer_id: String,
    pub request_id: String,
}

/// Sealed private-role request terms stored with the queue entry.
///
/// Holds only claim-check metadata. Never carries plaintext or credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct PendingRoleRequest {
    pub agent_id: String,
    pub agent_revision: u64,
    pub collaboration_ref: String,
    pub role_id: String,
    pub budget: u64,
    pub required_capabilities: Vec<String>,
    pub sealed_ref: String,
    pub integrity_digest: Vec<u8>,
    pub semantic_fingerprint: Vec<u8>,
    pub size: u32,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

/// Lifecycle status of one pending private-role request.
#[derive(Clone, PartialEq, Eq)]
pub enum PendingRoleStatus {
    Pending,
    Accepted(String),
    Expired,
}

/// Host-facing view after a read or mutation.
#[derive(Clone, PartialEq, Eq)]
pub struct PendingRoleView {
    pub revision: u64,
    pub request: PendingRoleRequest,
    pub attempts: u32,
    pub next_attempt_ms: u64,
    pub status: PendingRoleStatus,
}

impl PendingRoleView {
    pub fn exhausted(&self) -> bool {
        self.attempts >= super::constants::MAX_ATTEMPTS
    }
}

impl PendingRoleKey {
    pub(super) fn validate(&self) -> Result<(), PendingRoleError> {
        require_id(&self.project_id)?;
        require_id(&self.team_id)?;
        require_id(&self.sender_peer_id)?;
        require_id(&self.request_id)?;
        Ok(())
    }
}

impl PendingRoleRequest {
    pub(super) fn validate(&self) -> Result<(), PendingRoleError> {
        require_id(&self.agent_id)?;
        require_id(&self.collaboration_ref)?;
        require_id(&self.role_id)?;
        if self.agent_revision == 0
            || self.budget == 0
            || self.size == 0
            || self.size > super::constants::MAX_MESSAGE_BYTES
            || self.role_id.len() > MAX_CAPABILITY_LEN
        {
            return Err(PendingRoleError::Invalid);
        }
        if self.sealed_ref.trim().is_empty()
            || self.sealed_ref.len() > MAX_REF_LEN
            || self.sealed_ref.chars().any(char::is_control)
        {
            return Err(PendingRoleError::Invalid);
        }
        if self.integrity_digest.len() != DIGEST_LEN || self.semantic_fingerprint.len() != DIGEST_LEN {
            return Err(PendingRoleError::Invalid);
        }
        if self.required_capabilities.len() > MAX_CAPABILITIES {
            return Err(PendingRoleError::Invalid);
        }
        if self.required_capabilities.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(PendingRoleError::Invalid);
        }
        for capability in &self.required_capabilities {
            if capability.trim().is_empty()
                || capability.len() > MAX_CAPABILITY_LEN
                || capability.chars().any(char::is_control)
                || capability.trim() != capability
            {
                return Err(PendingRoleError::Invalid);
            }
        }
        if self.created_at_ms == 0 || self.expires_at_ms <= self.created_at_ms {
            return Err(PendingRoleError::Invalid);
        }
        let ttl = self
            .expires_at_ms
            .checked_sub(self.created_at_ms)
            .ok_or(PendingRoleError::Invalid)?;
        if ttl > MAX_TTL_MS {
            return Err(PendingRoleError::Invalid);
        }
        Ok(())
    }

    /// Terms compared for enqueue retries. Sealed reference and wall-clock times may differ.
    pub(super) fn same_terms(&self, other: &Self) -> bool {
        self.agent_id == other.agent_id
            && self.agent_revision == other.agent_revision
            && self.collaboration_ref == other.collaboration_ref
            && self.role_id == other.role_id
            && self.budget == other.budget
            && self.required_capabilities == other.required_capabilities
            && self.semantic_fingerprint == other.semantic_fingerprint
            && self.size == other.size
            && self.expires_at_ms - self.created_at_ms == other.expires_at_ms - other.created_at_ms
    }
}

fn require_id(value: &str) -> Result<(), PendingRoleError> {
    if value.trim().is_empty()
        || value.trim() != value
        || value.len() > MAX_ID_LEN
        || value.chars().any(char::is_control)
    {
        Err(PendingRoleError::Invalid)
    } else {
        Ok(())
    }
}
