use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use super::WorkError;

/// Opaque task identifier within a team.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskId(String);

impl TaskId {
    pub fn new(value: impl Into<String>) -> Result<Self, WorkError> {
        let value = value.into();
        if value.is_empty() {
            return Err(WorkError::InvalidId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Role that anycast work targets.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RoleId(String);

impl RoleId {
    pub fn new(value: impl Into<String>) -> Result<Self, WorkError> {
        let value = value.into();
        if value.is_empty() {
            return Err(WorkError::InvalidId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Agent or workload that holds a claim.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CallerId(String);

impl CallerId {
    pub fn new(value: impl Into<String>) -> Result<Self, WorkError> {
        let value = value.into();
        if value.is_empty() {
            return Err(WorkError::InvalidId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Exact private recipient bound into a Work offer.
///
/// `peer_id` must be the canonical 64-character lowercase hex Peer ID.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct PrivateRecipient {
    caller: CallerId,
    peer_id: String,
    agent_revision: u64,
}

impl PrivateRecipient {
    pub fn new(caller: CallerId, peer_id: String, agent_revision: u64) -> Result<Self, WorkError> {
        if caller.as_str().is_empty() || !is_canonical_peer_id(&peer_id) {
            return Err(WorkError::InvalidId);
        }
        if agent_revision == 0 {
            return Err(WorkError::InvalidRevision);
        }
        Ok(Self {
            caller,
            peer_id,
            agent_revision,
        })
    }

    pub fn caller(&self) -> &CallerId {
        &self.caller
    }

    pub fn peer_id(&self) -> &str {
        &self.peer_id
    }

    pub fn agent_revision(&self) -> u64 {
        self.agent_revision
    }
}

impl<'de> Deserialize<'de> for PrivateRecipient {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            caller: CallerId,
            peer_id: String,
            agent_revision: u64,
        }

        let raw = Raw::deserialize(deserializer)?;
        Self::new(raw.caller, raw.peer_id, raw.agent_revision).map_err(D::Error::custom)
    }
}

fn is_canonical_peer_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Idempotency key for an offer.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OfferId(String);

impl OfferId {
    pub fn new(value: impl Into<String>) -> Result<Self, WorkError> {
        let value = value.into();
        if value.is_empty() {
            return Err(WorkError::InvalidId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Idempotency key for a completion result.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResultId(String);

impl ResultId {
    pub fn new(value: impl Into<String>) -> Result<Self, WorkError> {
        let value = value.into();
        if value.is_empty() {
            return Err(WorkError::InvalidId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Host-supplied correlation handle. Never carries message content.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CorrelationId(String);

impl CorrelationId {
    pub fn new(value: impl Into<String>) -> Result<Self, WorkError> {
        let value = value.into();
        if value.is_empty() {
            return Err(WorkError::InvalidId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Host-supplied evidence reference. Never carries message content.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EvidenceRef(String);

impl EvidenceRef {
    pub fn new(value: impl Into<String>) -> Result<Self, WorkError> {
        let value = value.into();
        if value.is_empty() {
            return Err(WorkError::InvalidId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Declared capability required or granted for a claim.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CapabilityId(String);

impl CapabilityId {
    pub fn new(value: impl Into<String>) -> Result<Self, WorkError> {
        let value = value.into();
        if value.is_empty() {
            return Err(WorkError::InvalidId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Monotonically increasing claim fence. A late result must match the live token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FencingToken(u64);

impl FencingToken {
    pub const INITIAL: Self = Self(1);

    pub fn new(value: u64) -> Result<Self, WorkError> {
        if value == 0 {
            return Err(WorkError::InvalidFence);
        }
        Ok(Self(value))
    }

    pub fn get(self) -> u64 {
        self.0
    }

    pub(crate) fn next(self) -> Result<Self, WorkError> {
        let value = self.0.checked_add(1).ok_or(WorkError::InvalidFence)?;
        Ok(Self(value))
    }
}

/// Budget units authorized for the work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Budget(u64);

impl Budget {
    pub fn new(value: u64) -> Self {
        Self(value)
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

/// Instant as Unix milliseconds supplied by the trusted host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct UnixMillis(u64);

impl UnixMillis {
    pub fn new(value: u64) -> Self {
        Self(value)
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

/// Tenant, project, team and task that identify one work stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkScope {
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub task_id: TaskId,
}

impl WorkScope {
    pub fn new(
        tenant_id: impl Into<String>,
        project_id: impl Into<String>,
        team_id: impl Into<String>,
        task_id: TaskId,
    ) -> Result<Self, WorkError> {
        let tenant_id = tenant_id.into();
        let project_id = project_id.into();
        let team_id = team_id.into();
        if tenant_id.is_empty() || project_id.is_empty() || team_id.is_empty() {
            return Err(WorkError::InvalidScope);
        }
        Ok(Self {
            tenant_id,
            project_id,
            team_id,
            task_id,
        })
    }
}

/// Stream key for one task's offer and claim history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkStreamId {
    scope: WorkScope,
    key: String,
}

impl WorkStreamId {
    pub fn scope(&self) -> &WorkScope {
        &self.scope
    }
}

impl TryFrom<WorkScope> for WorkStreamId {
    type Error = WorkError;

    fn try_from(scope: WorkScope) -> Result<Self, Self::Error> {
        if scope.tenant_id.is_empty()
            || scope.project_id.is_empty()
            || scope.team_id.is_empty()
            || scope.task_id.as_str().is_empty()
        {
            return Err(WorkError::InvalidScope);
        }
        let key = format!(
            "work:{}:{}:{}:{}:{}{}{}{}",
            scope.tenant_id.len(),
            scope.project_id.len(),
            scope.team_id.len(),
            scope.task_id.as_str().len(),
            scope.tenant_id,
            scope.project_id,
            scope.team_id,
            scope.task_id.as_str(),
        );
        Ok(Self { scope, key })
    }
}

impl AsRef<str> for WorkStreamId {
    fn as_ref(&self) -> &str {
        &self.key
    }
}

impl std::fmt::Display for WorkStreamId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key)
    }
}
