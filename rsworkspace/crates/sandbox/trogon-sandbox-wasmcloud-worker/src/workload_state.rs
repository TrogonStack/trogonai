use serde::{Deserialize, Serialize};

/// A workload's lifecycle state as Desktop reports it. Only `running` has been observed on the wire;
/// the others come from the host's documented filter values. Anything else is preserved verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum WorkloadState {
    Pending,
    Running,
    Failed,
    Completed,
    Stopping,
    NotFound,
    Other(String),
}

impl From<String> for WorkloadState {
    fn from(value: String) -> Self {
        match value.as_str() {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "failed" => Self::Failed,
            "completed" => Self::Completed,
            "stopping" => Self::Stopping,
            "not_found" => Self::NotFound,
            _ => Self::Other(value),
        }
    }
}

impl From<WorkloadState> for String {
    fn from(value: WorkloadState) -> Self {
        match value {
            WorkloadState::Pending => "pending".to_string(),
            WorkloadState::Running => "running".to_string(),
            WorkloadState::Failed => "failed".to_string(),
            WorkloadState::Completed => "completed".to_string(),
            WorkloadState::Stopping => "stopping".to_string(),
            WorkloadState::NotFound => "not_found".to_string(),
            WorkloadState::Other(other) => other,
        }
    }
}

impl From<crate::washlet::WorkloadState> for WorkloadState {
    /// A washlet's states, as this worker tells them apart. `NOT_FOUND` has no state of its own
    /// here: the control answers "no workload" instead.
    fn from(state: crate::washlet::WorkloadState) -> Self {
        use crate::washlet::WorkloadState as Wire;
        match state {
            Wire::Starting | Wire::Unspecified => Self::Pending,
            Wire::Running => Self::Running,
            Wire::Error => Self::Failed,
            Wire::Completed => Self::Completed,
            Wire::Stopping => Self::Stopping,
            Wire::NotFound => Self::NotFound,
            Wire::Unknown => Self::Other("unknown".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_states_decode_and_unknown_ones_are_preserved() {
        let running: WorkloadState = serde_json::from_str("\"running\"").expect("decodes");
        assert_eq!(running, WorkloadState::Running);
        let odd: WorkloadState = serde_json::from_str("\"draining\"").expect("decodes");
        assert_eq!(odd, WorkloadState::Other("draining".to_string()));
        assert_eq!(serde_json::to_string(&odd).expect("encodes"), "\"draining\"");
    }
}
