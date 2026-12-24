use serde::{Deserialize, Serialize};

/// The lifecycle state InstaBox reports for a machine.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum MachineState {
    #[default]
    Creating,
    Starting,
    Running,
    Stopping,
    Stopped,
    Suspending,
    Suspended,
    Resuming,
    Deleting,
    Deleted,
    Error,
    Other(String),
}

impl MachineState {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Stopped | Self::Deleted | Self::Error)
    }
}

impl From<String> for MachineState {
    fn from(value: String) -> Self {
        match value.as_str() {
            "creating" => Self::Creating,
            "starting" => Self::Starting,
            "running" => Self::Running,
            "stopping" => Self::Stopping,
            "stopped" => Self::Stopped,
            "suspending" => Self::Suspending,
            "suspended" => Self::Suspended,
            "resuming" => Self::Resuming,
            "deleting" => Self::Deleting,
            "deleted" => Self::Deleted,
            "error" => Self::Error,
            _ => Self::Other(value),
        }
    }
}

impl From<MachineState> for String {
    fn from(value: MachineState) -> Self {
        match value {
            MachineState::Creating => "creating".into(),
            MachineState::Starting => "starting".into(),
            MachineState::Running => "running".into(),
            MachineState::Stopping => "stopping".into(),
            MachineState::Stopped => "stopped".into(),
            MachineState::Suspending => "suspending".into(),
            MachineState::Suspended => "suspended".into(),
            MachineState::Resuming => "resuming".into(),
            MachineState::Deleting => "deleting".into(),
            MachineState::Deleted => "deleted".into(),
            MachineState::Error => "error".into(),
            MachineState::Other(other) => other,
        }
    }
}
