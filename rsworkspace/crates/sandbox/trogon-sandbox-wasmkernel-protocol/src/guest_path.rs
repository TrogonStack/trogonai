use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::GuestPathError;

/// A path in the guest, not empty and without NUL bytes. A relative one starts at the home of the account the request
/// runs as.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct GuestPath(String);

impl GuestPath {
    pub fn new(path: impl Into<String>) -> Result<Self, GuestPathError> {
        let path = path.into();
        if path.is_empty() {
            return Err(GuestPathError::Empty);
        }
        if path.contains('\0') {
            return Err(GuestPathError::Nul);
        }
        Ok(Self(path))
    }

    /// The path in a form no guest tool takes for an option or for `-`, which `cat` reads as stdin and `cd` as the
    /// previous directory.
    pub fn as_operand(&self) -> Cow<'_, str> {
        if self.0.starts_with('/') {
            Cow::Borrowed(&self.0)
        } else {
            Cow::Owned(format!("./{}", self.0))
        }
    }
}

impl TryFrom<String> for GuestPath {
    type Error = GuestPathError;

    fn try_from(path: String) -> Result<Self, Self::Error> {
        Self::new(path)
    }
}

impl From<GuestPath> for String {
    fn from(path: GuestPath) -> Self {
        path.0
    }
}

#[cfg(test)]
mod tests;
