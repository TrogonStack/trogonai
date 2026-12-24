//! Two pieces of the record that look like free text and are not.
//!
//! Neither constructor names a [`crate::ValidationError`]. Nothing outside a
//! stored record builds one of these, and the only reader of a stored record
//! reports every one of these refusals the same way: the record is not one the runtime
//! wrote. A refusal a model never sees does not need a code a model matches on.

use std::borrow::Cow;
use std::fmt;

use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_text::model_safe::is_model_safe;
use trogonai_harness_types::ModelFailureDiagnostic;

use crate::limits::MAX_ROOT_USER_EVIDENCE_BYTES;

mod constants;

use constants::SEPARATOR_BYTES;

/// Why one queued turn stopped without finishing.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CancellationReason(Cow<'static, str>);

impl CancellationReason {
    /// The reason, if it is one.
    ///
    /// Non-empty and carrying no NUL.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Option<Self> {
        let raw = raw.into();
        if is_reason(raw.as_bytes()) {
            Some(Self(Cow::Owned(raw)))
        } else {
            None
        }
    }

    /// A reason fixed in the source, checked when the program is compiled.
    ///
    /// # Panics
    ///
    /// When `raw` would be refused by [`Self::new`]; in a `const` this stops
    /// the build instead.
    #[must_use]
    pub const fn from_static(raw: &'static str) -> Self {
        assert!(
            is_reason(raw.as_bytes()),
            "a fixed cancellation reason must be non-empty and carry no NUL"
        );
        Self(Cow::Borrowed(raw))
    }

    /// The reason as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A failure code and its detail, composed into a model failure diagnostic.
    ///
    /// The detail is cut to what the code and the separator leave behind, so a
    /// long detail costs detail instead of costing the whole reason. A detail
    /// that is not model-safe is dropped whole rather than sanitised, because
    /// half of an unsafe string is still an unsafe string, and then the code
    /// stands on its own.
    ///
    /// [`None`] only when there is nothing left to say, which is an empty code
    /// with no usable detail. That case is not collapsed into a default reason:
    /// a turn holding a made-up reason cannot be told apart from one holding a
    /// real one, and the caller that records nothing stays free to try again.
    #[must_use]
    pub fn diagnostic(code: &str, detail: &str) -> Option<Self> {
        let budget = ModelFailureDiagnostic::MAX_BYTES
            .saturating_sub(code.len())
            .saturating_sub(SEPARATOR_BYTES);
        let safe_detail = if is_model_safe(detail.as_bytes()) {
            prefix_by_bytes(detail, budget)
        } else {
            ""
        };
        if safe_detail.is_empty() {
            Self::new(prefix_by_bytes(code, ModelFailureDiagnostic::MAX_BYTES))
        } else {
            Self::new(format!("{code}: {safe_detail}"))
        }
    }
}

/// Whether `raw` is non-empty and carries no NUL.
const fn is_reason(raw: &[u8]) -> bool {
    if raw.is_empty() {
        return false;
    }
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == 0 {
            return false;
        }
        index += 1;
    }
    true
}

impl fmt::Display for CancellationReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// What the person at the top of the tree actually said.
///
/// One optional value instead: evidence that is there is evidence somebody has all of, and a
/// child holding none of it is a child that was told nothing rather than a child that was told
/// part of the story and does not know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootUserEvidence(Vec<String>);

impl RootUserEvidence {
    /// The evidence, if that is what it is.
    ///
    /// At least one message, none of them empty, and no more than
    /// [`MAX_ROOT_USER_EVIDENCE_BYTES`] between all of them.
    #[must_use]
    pub fn new(messages: Vec<String>) -> Option<Self> {
        if messages.is_empty() {
            return None;
        }
        let mut total: usize = 0;
        for message in &messages {
            if message.is_empty() {
                return None;
            }
            total = total.checked_add(message.len())?;
            if total > MAX_ROOT_USER_EVIDENCE_BYTES {
                return None;
            }
        }
        Some(Self(messages))
    }

    /// The evidence, where the caller will vouch for having all of it.
    ///
    /// `makeQueuedMessage` replaces the supplied messages with an empty slice whenever the
    /// check says no, so messages handed over beside a false claim are dropped rather than
    /// kept. Answering with [`None`] there is what keeps a caller from turning a claim it would
    /// not make into evidence a child acts on.
    #[must_use]
    pub fn claimed(messages: &[String], claimed_complete: bool) -> Option<Self> {
        if !claimed_complete {
            return None;
        }
        Self::new(messages.to_vec())
    }

    /// What was said, in the order it was said.
    #[must_use]
    pub fn messages(&self) -> &[String] {
        &self.0
    }
}

#[cfg(test)]
mod tests;
