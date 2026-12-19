/// Identifies one lineage of projection state. A change forces consumers to
/// discard their projection and read a fresh snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StateEpoch(String);

impl StateEpoch {
    pub(crate) fn fresh() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }

    pub fn new(value: impl Into<String>) -> Result<Self, ProjectionError> {
        let value = value.into();
        if value.is_empty() {
            return Err(ProjectionError::EmptyStateEpoch);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for StateEpoch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The JetStream stream sequence of the last event reflected in a projection
/// or snapshot. Zero means no event has been applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HostRevision(u64);

impl HostRevision {
    pub const ZERO: Self = Self(0);

    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl std::fmt::Display for HostRevision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProjectionState {
    Rebuilding,
    Live,
    Resyncing,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProjectionError {
    #[error("projection is not implemented: {0}")]
    NotImplemented(&'static str),
    #[error("state epoch must not be empty")]
    EmptyStateEpoch,
    #[error("snapshot id must not be empty")]
    EmptySnapshotId,
    #[error("projection is rebuilding and cannot serve a snapshot")]
    Unavailable,
    #[error("snapshot expired; start a new snapshot")]
    SnapshotExpired,
    #[error("projection state epoch changed during the operation")]
    StateEpochMismatch,
    #[error("session {0:?} is not present in the projection")]
    SessionNotFound(String),
    #[error("snapshot part {part} is outside the snapshot's {parts} parts")]
    InvalidPart { part: u32, parts: u32 },
}
