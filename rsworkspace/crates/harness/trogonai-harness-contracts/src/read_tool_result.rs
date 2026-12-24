//! What a `read_tool_result` call may ask for before anything is read back.

use crate::ToolRisk;

mod constants;
pub use constants::{EMPTY_HANDLE, READ_TOOL_RESULT_RISK};

/// What trimming and suffix restoration did to a handle the model copied.
///
/// The store names text results with a `.txt` suffix the preview often omits; image handles use
/// a different prefix and are never suffixed here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandleNormalization {
    /// The handle with leading and trailing ASCII whitespace removed.
    pub trimmed: String,
    /// A suffix restored because the model omitted one the store expects.
    pub suffix: &'static str,
}

impl HandleNormalization {
    /// The handle as the store should be asked.
    #[must_use]
    pub fn apply(&self) -> String {
        format!("{}{}", self.trimmed, self.suffix)
    }

    /// Whether the original handle should be replaced with [`Self::apply`].
    #[must_use]
    pub fn is_needed(&self, original: &str) -> bool {
        !self.suffix.is_empty() || original != self.trimmed
    }
}

/// Whether a handle names a stored image artifact rather than a text result.
#[must_use]
pub fn is_image_result_handle(handle: &str) -> bool {
    handle.starts_with("image-result-")
}

/// Normalizes a handle copied from a preview before the store is asked.
///
/// Admission runs before the store is reached, so both sides need to agree on trimming and
/// suffix restoration even when decode lives in another crate.
///
/// # Errors
///
/// Returns [`EMPTY_HANDLE`] when the handle is blank after ASCII whitespace is
/// removed.
pub fn normalize_admitted_handle(handle: &str) -> Result<String, &'static str> {
    let normalization = classify_handle_normalization(handle);
    if normalization.trimmed.is_empty() {
        return Err(EMPTY_HANDLE);
    }
    Ok(normalization.apply())
}

/// Classifies what normalization a copied handle needs before the store is asked.
///
/// Only stored text results whose names start with `result-` or name an image artifact receive
/// `.txt` when the model copied them without an extension; every other handle is trimmed only.
#[must_use]
pub fn classify_handle_normalization(handle: &str) -> HandleNormalization {
    let trimmed = handle.trim_matches([' ', '\t', '\r', '\n']);
    let suffix = if (trimmed.starts_with("result-") || is_image_result_handle(trimmed)) && !trimmed.contains('.') {
        ".txt"
    } else {
        ""
    };
    HandleNormalization {
        trimmed: trimmed.to_owned(),
        suffix,
    }
}

#[cfg(test)]
mod tests;
