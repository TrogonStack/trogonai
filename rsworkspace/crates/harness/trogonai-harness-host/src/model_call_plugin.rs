//! A policy a host offers around each model call of a turn.
//!
//! The policy is shown the outline of a request and the counts of an answered
//! call. It may keep the request, stop it, or add one bounded text after it.
//! The agent that runs the policy builds every message itself.

mod constants;
#[cfg(feature = "test-support")]
pub mod fixture;
#[cfg(test)]
mod tests;

use async_trait::async_trait;
use trogonai_harness_types::{ModelId, ProviderUsage, StepId};

pub use constants::{MAX_APPEND_BYTES, MAX_EXCERPT_BYTES, MAX_EXCERPTS, MAX_NOTICE_BYTES};

/// Which model call of a turn an invocation is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallIndex {
    /// The turn the call belongs to.
    pub turn: u64,
    /// The step of that turn the call answers.
    pub step: StepId,
    /// Where the call falls among the requests the turn has sent.
    pub call: u64,
    /// Which attempt of this step's call it is.
    pub attempt: u32,
}

/// The outline of the messages a request would carry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConversationShape {
    /// Every message in the request.
    pub messages: u32,
    /// Prompts the person wrote.
    pub user_messages: u32,
    /// Model replies.
    pub assistant_messages: u32,
    /// Tool results.
    pub tool_results: u32,
    /// Tool calls the replies requested.
    pub tool_calls: u32,
    /// Bytes of text across every message.
    pub text_bytes: u64,
}

/// The kinds of message an excerpt may be taken from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExcerptRole {
    /// A prompt the person wrote.
    User,
    /// A model reply.
    Assistant,
    /// A tool result.
    ToolResult,
}

/// The start of one message's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excerpt {
    /// The kind of message.
    pub role: ExcerptRole,
    /// At most [`MAX_EXCERPT_BYTES`] of text.
    pub text: String,
}

/// A request about to be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeforeCall {
    /// Which call it is.
    pub call: CallIndex,
    /// The outline of its messages.
    pub shape: ConversationShape,
    /// At most [`MAX_EXCERPTS`] excerpts, empty unless the host granted them.
    pub excerpts: Vec<Excerpt>,
}

impl BeforeCall {
    /// Checks that the excerpts stay within their bounds.
    ///
    /// # Errors
    /// Returns [`ModelCallPluginError::Input`] when they do not.
    pub fn check(&self) -> Result<(), ModelCallPluginError> {
        if self.excerpts.len() > MAX_EXCERPTS {
            return Err(ModelCallPluginError::Input("too many excerpts"));
        }
        if self
            .excerpts
            .iter()
            .any(|excerpt| excerpt.text.len() > MAX_EXCERPT_BYTES)
        {
            return Err(ModelCallPluginError::Input("an excerpt is too long"));
        }
        Ok(())
    }
}

/// What a request goes out with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallDecision {
    /// The messages as they are.
    Keep,
    /// Nothing: the call stops before dispatch.
    Abort,
    /// The messages followed by this text.
    Append(String),
}

impl CallDecision {
    /// This decision, when any text it appends is admissible.
    ///
    /// # Errors
    /// Returns [`ModelCallPluginError::Output`] when the text is refused.
    pub fn checked(self) -> Result<Self, ModelCallPluginError> {
        if let Self::Append(text) = &self {
            check_text(text, MAX_APPEND_BYTES, true)?;
        }
        Ok(self)
    }
}

/// An answered call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterCall {
    /// Which call answered.
    pub call: CallIndex,
    /// The model it went to.
    pub model: ModelId,
    /// What the provider said the call used.
    pub usage: ProviderUsage,
    /// Whether the call carried replaced messages.
    pub replaced: bool,
    /// How many tools the reply asked to run.
    pub reply_tool_calls: u32,
}

/// `notice`, when it is one admissible line.
///
/// # Errors
/// Returns [`ModelCallPluginError::Output`] when the line is refused.
pub fn checked_notice(notice: Option<String>) -> Result<Option<String>, ModelCallPluginError> {
    if let Some(text) = &notice {
        check_text(text, MAX_NOTICE_BYTES, false)?;
    }
    Ok(notice)
}

fn check_text(text: &str, limit: usize, multiline: bool) -> Result<(), ModelCallPluginError> {
    if text.len() > limit {
        return Err(ModelCallPluginError::Output("too long"));
    }
    if text.trim().is_empty() {
        return Err(ModelCallPluginError::Output("blank"));
    }
    let refused = |character: char| {
        let layout = multiline && matches!(character, '\n' | '\t');
        (character.is_control() && !layout) || matches!(character, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    if text.chars().any(refused) {
        return Err(ModelCallPluginError::Output("control character"));
    }
    Ok(())
}

/// Why one invocation gave no usable answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelCallPluginError {
    /// The plugin is busy or gone.
    #[error("the model-call plugin is unavailable")]
    Unavailable,
    /// The host offered input outside the plugin's bounds.
    #[error("the model-call input is out of bounds: {0}")]
    Input(&'static str),
    /// The plugin failed or ran out of its budget.
    #[error("the model-call plugin failed: {0}")]
    Failed(String),
    /// The plugin answered with text the host refuses.
    #[error("the model-call plugin answered invalid text: {0}")]
    Output(&'static str),
}

/// A policy asked around each model call of a turn.
#[async_trait(?Send)]
pub trait ModelCallConnector: Send + Sync {
    /// Decides what `input` goes out with.
    ///
    /// # Errors
    /// Returns [`ModelCallPluginError`] when no usable decision came back.
    async fn before_call(&self, input: BeforeCall) -> Result<CallDecision, ModelCallPluginError>;

    /// Hears what an answered call cost and may give a notice.
    ///
    /// # Errors
    /// Returns [`ModelCallPluginError`] when no usable answer came back.
    async fn after_call(&self, input: AfterCall) -> Result<Option<String>, ModelCallPluginError>;
}
