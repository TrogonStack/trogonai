//! What the runtime calls a URL elicitation it has put to the client.

use std::fmt;

/// The `trogonai-` prefixed id the runtime gives a URL elicitation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AcpUrlElicitationId(String);

impl AcpUrlElicitationId {
    /// What every one of these starts with.
    const PREFIX: &'static str = "trogonai-";

    /// Names the URL elicitation raised as outbound request `outbound_id`.
    ///
    /// The outbound number is unique for as long as the request is pending,
    /// which is exactly as long as this id has to be unique for.
    #[must_use]
    pub fn of_outbound(outbound_id: u64) -> Self {
        Self(format!("{}{outbound_id}", Self::PREFIX))
    }

    /// The id as the wire spells it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AcpUrlElicitationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests;
