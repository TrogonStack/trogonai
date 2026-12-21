use serde::{Deserialize, Serialize};

/// The lifecycle status Agent37 reports for an instance.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum InstanceStatus {
    Provisioning,
    Running,
    Sleeping,
    Stopped,
    Failed,
    Deleting,
    Deleted,
    Other(String),
}

impl InstanceStatus {
    /// A status the instance cannot leave on its own while a start is awaited, so waiting for it to run is pointless.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Stopped | Self::Failed | Self::Deleting | Self::Deleted)
    }
}

impl From<String> for InstanceStatus {
    fn from(value: String) -> Self {
        match value.as_str() {
            "provisioning" => Self::Provisioning,
            "running" => Self::Running,
            "sleeping" => Self::Sleeping,
            "stopped" => Self::Stopped,
            "failed" => Self::Failed,
            "deleting" => Self::Deleting,
            "deleted" => Self::Deleted,
            _ => Self::Other(value),
        }
    }
}

impl From<InstanceStatus> for String {
    fn from(value: InstanceStatus) -> Self {
        match value {
            InstanceStatus::Provisioning => "provisioning".into(),
            InstanceStatus::Running => "running".into(),
            InstanceStatus::Sleeping => "sleeping".into(),
            InstanceStatus::Stopped => "stopped".into(),
            InstanceStatus::Failed => "failed".into(),
            InstanceStatus::Deleting => "deleting".into(),
            InstanceStatus::Deleted => "deleted".into(),
            InstanceStatus::Other(other) => other,
        }
    }
}
