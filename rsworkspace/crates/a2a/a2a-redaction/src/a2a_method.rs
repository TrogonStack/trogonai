use std::fmt;
use std::str::FromStr;

use a2a::jsonrpc::methods;
use serde::{Deserialize, Serialize};

/// A2A wire methods. The serde wire form is the A2A v1.0 JSON-RPC method
/// name (e.g. `SendMessage`) from `as_str`, so JSON, `Display` and
/// `FromStr` share one representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(into = "&'static str", try_from = "String")]
pub enum A2aMethod {
    MessageSend,
    MessageStream,
    TasksGet,
    TasksList,
    TasksCancel,
    TasksResubscribe,
    PushNotificationSet,
    PushNotificationGet,
    PushNotificationList,
    PushNotificationDelete,
    AgentCard,
}

impl A2aMethod {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MessageSend => methods::SEND_MESSAGE,
            Self::MessageStream => methods::SEND_STREAMING_MESSAGE,
            Self::TasksGet => methods::GET_TASK,
            Self::TasksList => methods::LIST_TASKS,
            Self::TasksCancel => methods::CANCEL_TASK,
            Self::TasksResubscribe => methods::SUBSCRIBE_TO_TASK,
            Self::PushNotificationSet => methods::CREATE_PUSH_CONFIG,
            Self::PushNotificationGet => methods::GET_PUSH_CONFIG,
            Self::PushNotificationList => methods::LIST_PUSH_CONFIGS,
            Self::PushNotificationDelete => methods::DELETE_PUSH_CONFIG,
            Self::AgentCard => methods::GET_EXTENDED_AGENT_CARD,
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

impl From<A2aMethod> for &'static str {
    fn from(method: A2aMethod) -> Self {
        method.as_str()
    }
}

impl TryFrom<String> for A2aMethod {
    type Error = ParseA2aMethodError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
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
