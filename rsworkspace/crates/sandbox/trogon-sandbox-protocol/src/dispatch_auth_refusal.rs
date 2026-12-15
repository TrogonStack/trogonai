use serde::{Deserialize, Serialize};

use crate::constants::DISPATCH_AUTH_REFUSAL;

/// A worker's refusal of a request on authority grounds. It replaces the verb's own response, so a sender that
/// decodes the reply as that response sees a missing field instead of the reason.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DispatchAuthRefusal {
    error: String,
    message: String,
}

impl DispatchAuthRefusal {
    pub(crate) fn new(message: String) -> Self {
        Self {
            error: DISPATCH_AUTH_REFUSAL.to_owned(),
            message,
        }
    }

    /// The refusal `reply` carries, `None` when it is any other reply, including one that merely has an `error`
    /// field.
    pub fn from_reply(reply: &[u8]) -> Option<Self> {
        serde_json::from_slice::<Self>(reply)
            .ok()
            .filter(|refusal| refusal.error == DISPATCH_AUTH_REFUSAL)
    }

    /// The refusal code, always [`DISPATCH_AUTH_REFUSAL`].
    pub fn code(&self) -> &str {
        &self.error
    }

    /// Why the worker refused, in its words.
    pub fn message(&self) -> &str {
        &self.message
    }
}

#[cfg(test)]
mod tests;
