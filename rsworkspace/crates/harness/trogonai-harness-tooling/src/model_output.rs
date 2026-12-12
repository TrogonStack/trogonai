//! Tool output prepared for the model.

use trogonai_harness_text::{ModelText, is_model_safe};
use trogonai_harness_types::{ToolName, ToolResultMemory};

use crate::clamp_policy::OutputShape;
use crate::limits::OutputLimit;

/// A tool result cleared for the model, with whether the cap dropped anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedModelOutput {
    /// What the model receives.
    pub text: String,
    /// Whether the cap dropped anything.
    pub truncated: bool,
}

impl PreparedModelOutput {
    /// The text the model receives.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

/// Sanitizes without applying a cap.
#[must_use]
pub fn prepare_sanitized_output(raw: &str) -> String {
    ModelText::sanitized(raw).into_string()
}

/// Prepares one tool's result and reports whether the cap dropped anything.
#[must_use]
pub fn prepare_with_truncation(tool: &ToolName, raw: &str, limit: OutputLimit) -> PreparedModelOutput {
    let sanitized = ModelText::sanitized(raw).into_string();
    let capped = limit.apply_for(tool, sanitized);
    PreparedModelOutput {
        truncated: capped.was_truncated(),
        text: capped.text,
    }
}

/// A tool result cleared for the model.
///
/// A result is sanitized, then capped. Masking secret-shaped text was removed
/// upstream between pin `4f9b152f` and `8f2271f8`: the model envelope carries
/// verbatim assignments and truncation notices name byte counts only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelOutput {
    text: String,
    raw_bytes: usize,
    dropped_bytes: usize,
    was_replaced: bool,
    was_clamped: bool,
}

impl ModelOutput {
    /// Prepares one tool's result.
    #[must_use]
    pub fn prepare(tool: &ToolName, raw: &str, limit: OutputLimit) -> Self {
        Self::from_sanitized(tool, ModelText::sanitized(raw), raw.len(), limit)
    }

    /// Prepares a result that is not known to be text.
    ///
    /// A tool that read a binary returns bytes no provider will accept, and the
    /// substitution says so rather than failing the call.
    #[must_use]
    pub fn prepare_bytes(tool: &ToolName, raw: &[u8], limit: OutputLimit) -> Self {
        Self::from_sanitized(tool, ModelText::from_bytes(raw), raw.len(), limit)
    }

    /// Prepares one tool's result, cutting it by the tool's own shape before
    /// the cap.
    ///
    /// A result that has to be described rather than sent keeps its whole
    /// description, so the shape never cuts it apart. The cap still applies to
    /// what the shape kept, so no shape can raise the ceiling. Without a shape
    /// this is [`Self::prepare`].
    #[must_use]
    pub fn prepare_shaped(tool: &ToolName, raw: &str, shape: Option<OutputShape>, limit: OutputLimit) -> Self {
        match shaped(raw, shape) {
            Some(shaped) => Self::prepare_cut(tool, &shaped, raw.len(), limit),
            None => Self::prepare(tool, raw, limit),
        }
    }

    /// Prepares a result the tool's own shape already cut from `raw_bytes`.
    pub(crate) fn prepare_cut(tool: &ToolName, shaped: &str, raw_bytes: usize, limit: OutputLimit) -> Self {
        Self {
            was_clamped: true,
            ..Self::from_sanitized(tool, ModelText::sanitized(shaped), raw_bytes, limit)
        }
    }

    fn from_sanitized(tool: &ToolName, sanitized: ModelText<'_>, raw_bytes: usize, limit: OutputLimit) -> Self {
        let was_replaced = sanitized.was_replaced();
        let capped = limit.apply_for(tool, sanitized.into_string());
        Self {
            text: capped.text,
            raw_bytes,
            dropped_bytes: capped.dropped_bytes,
            was_replaced,
            was_clamped: false,
        }
    }

    /// What is worth remembering about this result once the text is clamped.
    #[must_use]
    pub fn memory(&self) -> ToolResultMemory {
        ToolResultMemory::inline(self.raw_bytes, self.text.len(), self.was_truncated())
    }

    /// The text the model receives.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The text the model receives, owned.
    #[must_use]
    pub fn into_string(self) -> String {
        self.text
    }

    /// Size of the result before any of this ran.
    #[must_use]
    pub fn raw_bytes(&self) -> usize {
        self.raw_bytes
    }

    /// Size of what the model receives.
    #[must_use]
    pub fn stored_bytes(&self) -> usize {
        self.text.len()
    }

    /// Whether the tool's shape or the cap dropped anything.
    #[must_use]
    pub fn was_truncated(&self) -> bool {
        self.was_clamped || self.dropped_bytes > 0
    }

    /// Whether the tool's own shape cut the result.
    #[must_use]
    pub(crate) fn was_clamped(&self) -> bool {
        self.was_clamped
    }

    /// Whether the result could not be sent as it was and was described instead.
    #[must_use]
    pub fn was_replaced(&self) -> bool {
        self.was_replaced
    }
}

/// `raw` as the tool's own shape keeps it, or `None` when the shape kept all of
/// it.
///
/// Text that cannot go to the model as it is gets described instead, and the
/// description is never cut.
pub(crate) fn shaped(raw: &str, shape: Option<OutputShape>) -> Option<String> {
    if !is_model_safe(raw.as_bytes()) {
        return None;
    }
    shape?.apply_clamped(raw)
}

/// Whether the model projection of `raw` is byte-identical to `raw`.
#[must_use]
pub fn model_projection_preserves_text(raw: &[u8]) -> bool {
    let sanitized = ModelText::from_bytes(raw);
    raw == sanitized.as_str().as_bytes()
}

#[cfg(test)]
mod tests;
