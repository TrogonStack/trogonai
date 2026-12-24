//! How a prompt turn ends when the input or execution is at fault.

use crate::jsonrpc::{RpcError, error_code};
use crate::prompt_seam::TerminalOutcome;

/// Why a prompt's input could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PromptInputFailureError {
    /// This runtime does not accept image blocks in a prompt.
    #[error("Image prompt blocks are not supported in this runtime")]
    UnsupportedPromptImage,
    /// An image block was malformed or inconsistent.
    #[error("Invalid image prompt block")]
    InvalidPromptImage,
    /// An image exceeded the size limit.
    #[error("Image prompt exceeds size limit")]
    ImageTooLarge,
    /// A version 2 prompt carried no content block. Version 2 reports this
    /// as its own error; version 1 refuses it as [`Self::BlankPrompt`].
    #[error("A prompt requires at least one content block")]
    EmptyPrompt,
    /// A prompt with no block, or whose blocks carry nothing but whitespace.
    /// Run as a turn, the model would pick a task of its own; both versions
    /// refuse it, except a recovery that carries on an open turn.
    #[error("The prompt is empty")]
    BlankPrompt,
    /// A version 2 prompt carried a block of a type this agent did not
    /// advertise. Version 1 skips such a block; version 2 refuses the prompt.
    #[error("Unsupported prompt content type")]
    UnadvertisedContent,
}

/// Why a prompt could not run after its input was accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PromptExecutionFailureError {
    /// The selected model cannot accept image prompts.
    #[error("Image prompts are unavailable for the selected model")]
    ModelImageCapabilityUnavailable,
    /// A subscription route cannot carry native image prompts.
    #[error("Image prompts are unavailable for the selected model")]
    SubscriptionNativeImageUnavailable,
}

/// Former name of [`PromptInputFailureError`].
pub type PromptInputFailure = PromptInputFailureError;

/// Former name of [`PromptExecutionFailureError`].
pub type PromptExecutionFailure = PromptExecutionFailureError;

/// The terminal outcome for a prompt input fault.
#[must_use]
pub fn prompt_input_failure(failure: PromptInputFailureError) -> TerminalOutcome {
    TerminalOutcome::RpcError(RpcError::new(error_code::INVALID_PARAMS, failure.to_string()))
}

/// The terminal outcome for a prompt execution fault.
#[must_use]
pub fn prompt_execution_failure(failure: PromptExecutionFailureError) -> TerminalOutcome {
    TerminalOutcome::RpcError(RpcError::new(error_code::INVALID_PARAMS, failure.to_string()))
}

#[cfg(test)]
mod tests;
