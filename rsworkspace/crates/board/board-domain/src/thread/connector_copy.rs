use serde::{Deserialize, Serialize};

use super::{ConnectorTarget, ThreadError};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "CopyInput", into = "CopyInput")]
pub struct ConnectorCopy {
    thread: ConnectorTarget,
    message: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct CopyInput {
    thread: ConnectorTarget,
    message: String,
}

impl ConnectorCopy {
    pub fn new(thread: ConnectorTarget, message: String) -> Result<Self, ThreadError> {
        CopyInput { thread, message }.try_into()
    }
    pub fn thread(&self) -> &ConnectorTarget {
        &self.thread
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl TryFrom<CopyInput> for ConnectorCopy {
    type Error = ThreadError;
    fn try_from(input: CopyInput) -> Result<Self, Self::Error> {
        if !(1..=300).contains(&input.message.encode_utf16().count()) || input.message.contains('\0') {
            return Err(ThreadError::Invalid("connector copy"));
        }
        Ok(Self {
            thread: input.thread,
            message: input.message,
        })
    }
}

impl From<ConnectorCopy> for CopyInput {
    fn from(value: ConnectorCopy) -> Self {
        Self {
            thread: value.thread,
            message: value.message,
        }
    }
}
