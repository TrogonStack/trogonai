use serde::{Deserialize, Serialize};

/// `WorkloadState`, as the host names it on the wire.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkloadState {
    #[default]
    #[serde(rename = "WORKLOAD_STATE_UNSPECIFIED")]
    Unspecified,
    #[serde(rename = "WORKLOAD_STATE_STARTING")]
    Starting,
    #[serde(rename = "WORKLOAD_STATE_RUNNING")]
    Running,
    #[serde(rename = "WORKLOAD_STATE_COMPLETED")]
    Completed,
    #[serde(rename = "WORKLOAD_STATE_STOPPING")]
    Stopping,
    #[serde(rename = "WORKLOAD_STATE_ERROR")]
    Error,
    #[serde(rename = "WORKLOAD_STATE_NOT_FOUND")]
    NotFound,
    /// A state a newer host added.
    #[serde(other)]
    Unknown,
}

impl WorkloadState {
    /// The name the host writes on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unspecified => "WORKLOAD_STATE_UNSPECIFIED",
            Self::Starting => "WORKLOAD_STATE_STARTING",
            Self::Running => "WORKLOAD_STATE_RUNNING",
            Self::Completed => "WORKLOAD_STATE_COMPLETED",
            Self::Stopping => "WORKLOAD_STATE_STOPPING",
            Self::Error => "WORKLOAD_STATE_ERROR",
            Self::NotFound => "WORKLOAD_STATE_NOT_FOUND",
            Self::Unknown => "WORKLOAD_STATE_UNKNOWN",
        }
    }
}
