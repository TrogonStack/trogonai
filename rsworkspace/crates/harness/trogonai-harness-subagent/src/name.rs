//! The two names this domain will accept that no other crate already spells.
//!
//! A child's identity and the model it runs on are [`trogonai_harness_types::SubagentId`] and
//! [`trogonai_harness_types::ModelId`], which the whole port already shares. What is left is
//! what a child is *called* and what one operation is called, and those are here
//! rather than as bare strings so a name that exists has already been checked
//! and the check cannot be forgotten at a fourth call site.

use std::fmt;

use trogonai_harness_types::BoundOperationId;
use trogonai_harness_types::hash::ContentHash;

use crate::limits::{MAX_NAME_BYTES, MAX_OPERATION_ID_BYTES};
use crate::validation::{ValidationError, within_bounded_text};

/// What a child, or one of the milestones it reports, is called.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SubagentName(String);

impl SubagentName {
    /// The name, if it is one.
    ///
    /// # Errors
    ///
    /// [`ValidationError::InvalidName`] when it is empty, longer than
    /// [`MAX_NAME_BYTES`], or carries a NUL.
    pub fn new(raw: impl Into<String>) -> Result<Self, ValidationError> {
        let raw = raw.into();
        if within_bounded_text(&raw, MAX_NAME_BYTES) {
            Ok(Self(raw))
        } else {
            Err(ValidationError::InvalidName)
        }
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The owned text.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for SubagentName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// What one thing somebody asked the manager to do is called.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OperationId(String);

impl OperationId {
    /// The operation id, if it is one.
    ///
    /// # Errors
    ///
    /// [`ValidationError::InvalidOperationId`] when it is empty, longer than
    /// [`MAX_OPERATION_ID_BYTES`], or carries whitespace or a control byte.
    pub fn new(raw: impl Into<String>) -> Result<Self, ValidationError> {
        let raw = raw.into();
        let usable = !raw.is_empty()
            && raw.len() <= MAX_OPERATION_ID_BYTES
            && !raw
                .chars()
                .any(|character| character.is_control() || character.is_whitespace());
        if usable {
            Ok(Self(raw))
        } else {
            Err(ValidationError::InvalidOperationId)
        }
    }

    /// The id an invocation is reported under.
    ///
    /// An invocation identifier arrives from whoever built the tool call, so it
    /// can be any shape at all. One that is already an operation id is kept, so
    /// that a caller reading the answer finds the identifier it sent; one that
    /// is not is replaced by the digest of itself, which is stable, bounded and
    /// says nothing the identifier did not already say.
    #[must_use]
    pub fn for_invocation(invocation_id: &str) -> Self {
        Self::new(invocation_id).unwrap_or_else(|_| Self(format!("call_{}", ContentHash::of(invocation_id.as_bytes()))))
    }

    /// The operation id a digest names.
    ///
    /// A digest is written as sixty-four lowercase hex characters, which is
    /// always an operation id.
    #[must_use]
    pub(crate) fn of_digest(digest: ContentHash) -> Self {
        Self(digest.to_string())
    }

    /// The operation id the manager issued itself.
    ///
    /// The issued format is at most a hundred ASCII bytes with no whitespace
    /// or control byte, so it is always an operation id.
    #[must_use]
    pub(crate) fn issued(bound: &BoundOperationId) -> Self {
        Self(bound.to_string())
    }

    /// The operation id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The owned text.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for OperationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests;
