use serde::{Deserialize, Serialize};

/// The `error` code of the reply a worker's verified subscription sends in place of a response when it refuses a
/// request that is unsigned, signed with the wrong key, expired, or scoped to a different assignment.
pub const DISPATCH_AUTH_REFUSAL: &str = "dispatch_auth";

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
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_dispatch_auth_refusal() -> Result<(), serde_json::Error> {
        let refusal = DispatchAuthRefusal::new("dispatch is not signed".into());
        let reply = serde_json::to_vec(&refusal)?;

        assert_eq!(DispatchAuthRefusal::from_reply(&reply), Some(refusal));
        for other in [
            &br#"{"error":"something_else","message":"x"}"#[..],
            br#"{"outcome":"cleaned"}"#,
            br#"{"error":"dispatch_auth"}"#,
            b"not json",
        ] {
            assert_eq!(DispatchAuthRefusal::from_reply(other), None);
        }
        Ok(())
    }
}
