use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ConnectorOriginInput")]
pub struct ConnectorOrigin {
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    thread: String,
    message: String,
    subthread: Option<String>,
    context: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ConnectorOriginInput {
    pub channel: Option<String>,
    pub thread: String,
    pub message: String,
    pub subthread: Option<String>,
    pub context: Option<String>,
}

#[derive(Debug, Error)]
#[error("invalid connector origin")]
pub struct ConnectorOriginError;

fn bounded(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.encode_utf16().count()) && !value.contains('\0')
}

impl TryFrom<ConnectorOriginInput> for ConnectorOrigin {
    type Error = ConnectorOriginError;

    fn try_from(input: ConnectorOriginInput) -> Result<Self, Self::Error> {
        if !bounded(&input.thread, 3, 300)
            || !bounded(&input.message, 1, 300)
            || input.channel.as_deref().is_some_and(|value| !bounded(value, 3, 300))
            || input.subthread.as_deref().is_some_and(|value| !bounded(value, 3, 300))
            || input.context.as_deref().is_some_and(|value| !bounded(value, 0, 300))
        {
            return Err(ConnectorOriginError);
        }
        Ok(Self {
            channel: input.channel,
            thread: input.thread,
            message: input.message,
            subthread: input.subthread,
            context: input.context,
        })
    }
}

impl ConnectorOrigin {
    pub fn channel(&self) -> Option<&str> {
        self.channel.as_deref()
    }

    pub fn thread(&self) -> &str {
        &self.thread
    }

    pub fn subthread(&self) -> Option<&str> {
        self.subthread.as_deref()
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}
