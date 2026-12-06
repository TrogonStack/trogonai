use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// A2A wire methods. The serde wire form is the canonical slash-delimited
/// string (e.g. `SendMessage`), matching `as_str` / `Display` / `FromStr`
/// so the same value round-trips across JSON and string parsing without
/// silently switching representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum A2aMethod {
    #[serde(rename = "SendMessage")]
    MessageSend,
    #[serde(rename = "SendStreamingMessage")]
    MessageStream,
    #[serde(rename = "GetTask")]
    TasksGet,
    #[serde(rename = "ListTasks")]
    TasksList,
    #[serde(rename = "CancelTask")]
    TasksCancel,
    #[serde(rename = "SubscribeToTask")]
    TasksResubscribe,
    #[serde(rename = "CreateTaskPushNotificationConfig")]
    PushNotificationSet,
    #[serde(rename = "GetTaskPushNotificationConfig")]
    PushNotificationGet,
    #[serde(rename = "ListTaskPushNotificationConfigs")]
    PushNotificationList,
    #[serde(rename = "DeleteTaskPushNotificationConfig")]
    PushNotificationDelete,
    #[serde(rename = "GetExtendedAgentCard")]
    AgentCard,
}

impl A2aMethod {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MessageSend => "SendMessage",
            Self::MessageStream => "SendStreamingMessage",
            Self::TasksGet => "GetTask",
            Self::TasksList => "ListTasks",
            Self::TasksCancel => "CancelTask",
            Self::TasksResubscribe => "SubscribeToTask",
            Self::PushNotificationSet => "CreateTaskPushNotificationConfig",
            Self::PushNotificationGet => "GetTaskPushNotificationConfig",
            Self::PushNotificationList => "ListTaskPushNotificationConfigs",
            Self::PushNotificationDelete => "DeleteTaskPushNotificationConfig",
            Self::AgentCard => "GetExtendedAgentCard",
        }
    }

    pub fn all() -> &'static [Self] {
        &[
            Self::MessageSend,
            Self::MessageStream,
            Self::TasksGet,
            Self::TasksList,
            Self::TasksCancel,
            Self::TasksResubscribe,
            Self::PushNotificationSet,
            Self::PushNotificationGet,
            Self::PushNotificationList,
            Self::PushNotificationDelete,
            Self::AgentCard,
        ]
    }
}

impl fmt::Display for A2aMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown A2A method: {value}")]
pub struct ParseA2aMethodError {
    pub value: String,
}

impl FromStr for A2aMethod {
    type Err = ParseA2aMethodError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::all()
            .iter()
            .copied()
            .find(|method| method.as_str() == value)
            .ok_or_else(|| ParseA2aMethodError {
                value: value.to_owned(),
            })
    }
}

#[cfg(test)]
mod tests;
