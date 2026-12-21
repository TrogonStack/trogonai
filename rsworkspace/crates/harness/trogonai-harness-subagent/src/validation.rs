//! What the domain refuses, and the text rules shared across the refusals.

use trogonai_harness_types::{ModelId, SessionId};

use crate::limits::{MAX_AGENT_NAME_BYTES, MAX_INSTRUCTIONS_BYTES, MAX_MODEL_BYTES};

/// Something wrong with what was asked of the subagent domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ValidationError {
    /// The command named no branch, or more than one.
    #[error("exactly one of create, inspect, message, relationship, configure or lifecycle")]
    InvalidBranchSelection,
    /// A message command named neither send nor milestone, or named both.
    #[error("exactly one of send or milestone")]
    InvalidNestedBranchSelection,
    /// Creating a child without saying what it is called.
    #[error("a child needs a name")]
    MissingName,
    /// Creating a child without saying whether it outlives its prompt.
    #[error("a child needs a mode")]
    MissingMode,
    /// Creating a one-off child with nothing for it to do.
    #[error("a one-off child needs a prompt")]
    MissingOneOffPrompt,
    /// Inspecting without saying which child.
    #[error("inspecting needs the id of a child")]
    MissingInspectId,
    /// The id could not name a child.
    #[error("that is not the id of a child")]
    InvalidId,
    /// The name was empty, too long, or carried a NUL.
    #[error("that is not a name")]
    InvalidName,
    /// The model was empty, too long, or carried a NUL.
    #[error("that is not a model")]
    InvalidModel,
    /// The prompt was empty, too long, or carried a NUL.
    #[error("that is not a prompt")]
    InvalidPrompt,
    /// The message was empty, too long, or carried a NUL.
    #[error("that is not a message")]
    InvalidMessage,
    /// The operation id was empty, too long, or carried whitespace.
    #[error("that is not the id of an operation")]
    InvalidOperationId,
    /// The reporting policy does not describe a run of reports that ends.
    #[error("that notification policy does not describe reports that end")]
    InvalidNotificationPolicy,
    /// The same milestone was named twice.
    #[error("that milestone was named twice")]
    DuplicateMilestone,
    /// The same stop condition was named twice.
    #[error("that stop condition was named twice")]
    DuplicateStopCondition,
    /// The sections asked for were none, too many, or repeated.
    #[error("ask for between one and one of each inspection section")]
    InvalidInspectSections,
    /// Waiting was asked for where waiting cannot happen.
    #[error("waiting needs the status section, no cursor, a condition and a timeout")]
    InvalidInspectWait,
    /// The cursor did not come from a previous page.
    #[error("that cursor did not come from a page of this child")]
    InvalidCursor,
    /// The page size was zero or larger than a page may be.
    #[error("that is not a page size")]
    InvalidPageLimit,
    /// The relationship change does not describe a move that could happen.
    #[error("that relationship change cannot be made")]
    InvalidRelationship,
    /// Reconfiguring a child while changing nothing about it.
    #[error("reconfiguring needs something to change")]
    EmptyConfiguration,
}

impl ValidationError {
    /// The code this refusal is reported to the model under.
    ///
    /// Separate from the sentence [`std::fmt::Display`] writes. The sentence is
    /// for a reader; this is what a caller matches on and what the runtime writes into
    /// the answer document, so it is fixed even when the sentence is reworded.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidBranchSelection => "invalid_branch_selection",
            Self::InvalidNestedBranchSelection => "invalid_nested_branch_selection",
            Self::MissingName => "missing_name",
            Self::MissingMode => "missing_mode",
            Self::MissingOneOffPrompt => "missing_one_off_prompt",
            Self::MissingInspectId => "missing_inspect_id",
            Self::InvalidId => "invalid_id",
            Self::InvalidName => "invalid_name",
            Self::InvalidModel => "invalid_model",
            Self::InvalidPrompt => "invalid_prompt",
            Self::InvalidMessage => "invalid_message",
            Self::InvalidOperationId => "invalid_operation_id",
            Self::InvalidNotificationPolicy => "invalid_notification_policy",
            Self::DuplicateMilestone => "duplicate_milestone",
            Self::DuplicateStopCondition => "duplicate_stop_condition",
            Self::InvalidInspectSections => "invalid_inspect_sections",
            Self::InvalidInspectWait => "invalid_inspect_wait",
            Self::InvalidCursor => "invalid_cursor",
            Self::InvalidPageLimit => "invalid_page_limit",
            Self::InvalidRelationship => "invalid_relationship",
            Self::EmptyConfiguration => "empty_configuration",
        }
    }
}

/// Whether text is something the domain will carry at all.
#[must_use]
pub fn within_bounded_text(text: &str, max_bytes: usize) -> bool {
    !text.is_empty() && text.len() <= max_bytes && !text.contains('\0')
}

/// The text, if the domain will carry it, and the given refusal otherwise.
///
/// # Errors
///
/// `invalid`, whichever refusal the caller decided this text earns.
pub fn validate_bounded_text(text: &str, max_bytes: usize, invalid: ValidationError) -> Result<(), ValidationError> {
    if within_bounded_text(text, max_bytes) {
        Ok(())
    } else {
        Err(invalid)
    }
}

/// The session this id names.
///
/// # Errors
///
/// [`ValidationError::InvalidId`] when nothing could be called this.
pub fn validate_id(raw: &str) -> Result<SessionId, ValidationError> {
    SessionId::new(raw).map_err(|_| ValidationError::InvalidId)
}

/// Whether a persistent child agent may be called this.
///
/// Stricter than [`crate::name::SubagentName`]: a tool-facing agent name starts
/// with a lowercase letter or digit and carries only lowercase letters, digits,
/// underscores and hyphens after that.
#[must_use]
pub fn valid_agent_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_AGENT_NAME_BYTES {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    chars.all(|character| {
        character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_' || character == '-'
    })
}

/// Whether persistent instructions are text a child may carry.
///
/// Empty instructions are allowed; what is refused is text that is too long or
/// that ends early everywhere it is written.
#[must_use]
pub fn valid_instructions(instructions: &str) -> bool {
    instructions.len() <= MAX_INSTRUCTIONS_BYTES && !instructions.contains('\0')
}

/// The model this name asks for.
///
/// [`ModelId`] carries what a model slug is across the whole port; the byte
/// bound is this domain's own, so it is checked here rather than pushed down
/// onto every other caller of `ModelId`.
///
/// # Errors
///
/// [`ValidationError::InvalidModel`] when no model could be called this.
pub fn validate_model(raw: &str) -> Result<ModelId, ValidationError> {
    if !within_bounded_text(raw, MAX_MODEL_BYTES) {
        return Err(ValidationError::InvalidModel);
    }
    ModelId::new(raw).map_err(|_| ValidationError::InvalidModel)
}

#[cfg(test)]
mod tests;
