//! Text a model is allowed to receive.

use std::borrow::Cow;

/// Whether bytes can go to a model as they are.
///
/// A NUL byte truncates the value inside most providers' parsers, and invalid
/// UTF-8 is rejected outright, so both are refused here where the substitution
/// can still say what happened.
#[must_use]
pub fn is_model_safe(bytes: &[u8]) -> bool {
    !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

/// Text cleared for a model, with unsafe input replaced by a description of it.
///
/// The replacement names the byte count rather than dropping the value silently,
/// because a tool that returned a binary is a fact the model can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelText<'a>(Cow<'a, str>);

impl<'a> ModelText<'a> {
    /// Clears already-decoded text, which can still carry a NUL.
    #[must_use]
    pub fn sanitized(text: &'a str) -> Self {
        Self::from_bytes(text.as_bytes())
    }

    /// Clears raw bytes, covering invalid UTF-8 as well.
    #[must_use]
    pub fn from_bytes(bytes: &'a [u8]) -> Self {
        if let Ok(text) = std::str::from_utf8(bytes)
            && !bytes.contains(&0)
        {
            return Self(Cow::Borrowed(text));
        }
        Self(Cow::Owned(format!(
            "binary or non-utf8 tool output omitted ({} bytes)",
            bytes.len()
        )))
    }

    /// The cleared text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the original was replaced.
    #[must_use]
    pub fn was_replaced(&self) -> bool {
        matches!(self.0, Cow::Owned(_))
    }

    /// The cleared text, owned.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0.into_owned()
    }
}

#[cfg(test)]
mod tests;
