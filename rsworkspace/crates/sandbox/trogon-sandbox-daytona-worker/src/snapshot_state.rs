use serde::Deserialize;

/// Build status of a Daytona filesystem image.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotState {
    Queued,
    Pending,
    Building,
    #[serde(rename = "ready")]
    Active,
    Failed,
    #[serde(other)]
    Unknown,
}

impl SnapshotState {
    pub fn is_failed(self) -> bool {
        self == Self::Failed
    }
}
