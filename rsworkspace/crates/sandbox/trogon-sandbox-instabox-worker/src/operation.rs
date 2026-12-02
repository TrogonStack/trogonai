use serde::Deserialize;

use crate::{ApiErrorCode, Machine, MachineId};

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum OperationState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Other(String),
}

impl OperationState {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed)
    }
}

impl<'de> Deserialize<'de> for OperationState {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(match value.as_str() {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            _ => Self::Other(value),
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct OperationError {
    #[serde(default)]
    pub code: Option<String>,
}

/// The progress of a change to a machine.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub id: String,
    pub machine_id: MachineId,
    #[serde(rename = "type")]
    pub kind: String,
    pub state: OperationState,
    #[serde(default)]
    pub error: Option<OperationError>,
    #[serde(default)]
    pub machine: Option<Machine>,
}

impl Operation {
    pub fn failure_code(&self) -> Option<ApiErrorCode> {
        let code = self.error.as_ref()?.code.as_deref()?;
        ApiErrorCode::parse(serde_json::json!({"error": {"code": code}}).to_string().as_bytes())
    }
}
