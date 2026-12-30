//! A bounded plugin run around each model call, as a [`ModelCallHook`].
//!
//! The plugin sees the outline of a request and the counts of an answered
//! call. It may keep the request, stop it, or add one user message after it.
//! Every message it was shown goes out unchanged and in order, so tool calls,
//! permission feedback and provider replay data stay the host's.

mod constants;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{ProviderError, VerifiedAttachments};
use trogonai_harness_host::model_call_plugin::{
    AfterCall, BeforeCall, CallDecision, CallIndex, ConversationShape, Excerpt, ExcerptRole, MAX_EXCERPT_BYTES,
    MAX_EXCERPTS, ModelCallConnector, checked_notice,
};
use trogonai_harness_types::{Message, ToolCallId};

use crate::model_call_hook::{CallMessages, ModelCallHook, ModelCallIndex, ModelCallReport, ModelStepReport};

use constants::PLUGIN_PREFIX;

/// A plugin a launch may run around each model call.
#[derive(Clone)]
pub struct ModelCallPlugin {
    connector: Arc<dyn ModelCallConnector>,
    excerpts: bool,
}

impl std::fmt::Debug for ModelCallPlugin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelCallPlugin")
            .field("excerpts", &self.excerpts)
            .finish_non_exhaustive()
    }
}

impl ModelCallPlugin {
    /// The plugin `connector` reaches, shown only the outline of each request.
    #[must_use]
    pub fn new(connector: Arc<dyn ModelCallConnector>) -> Self {
        Self {
            connector,
            excerpts: false,
        }
    }

    /// Also shows the plugin the start of the latest prompts, replies and
    /// tool results. System instructions, permission feedback, runtime notes
    /// and external observations stay withheld.
    #[must_use]
    pub const fn with_excerpts(mut self) -> Self {
        self.excerpts = true;
        self
    }

    /// The hook that runs this plugin, after `inner` when there is one.
    #[must_use]
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "a launch holds its model-call hook behind an Arc, and the hook runs on one executor"
    )]
    pub fn hook(self, inner: Option<Arc<dyn ModelCallHook>>) -> Arc<dyn ModelCallHook> {
        Arc::new(PluginHook { plugin: self, inner })
    }

    /// The hook a child turn runs: this plugin, shown only the outline of
    /// each request, and with no parent hook behind it.
    #[must_use]
    pub fn child_hook(&self) -> Arc<dyn ModelCallHook> {
        Self {
            connector: Arc::clone(&self.connector),
            excerpts: false,
        }
        .hook(None)
    }
}

struct PluginHook {
    plugin: ModelCallPlugin,
    inner: Option<Arc<dyn ModelCallHook>>,
}

#[async_trait(?Send)]
impl ModelCallHook for PluginHook {
    fn child_hook(&self) -> Option<Arc<dyn ModelCallHook>> {
        Some(self.plugin.child_hook())
    }

    fn typed_statuses(&self) -> bool {
        self.inner.as_ref().is_some_and(|inner| inner.typed_statuses())
    }

    fn cutoff_notice(&self) -> Option<&'static str> {
        self.inner.as_ref().and_then(|inner| inner.cutoff_notice())
    }

    async fn before_call(&self, call: ModelCallIndex, assembled: &[Message]) -> CallMessages {
        let chosen = match &self.inner {
            Some(inner) => inner.before_call(call, assembled).await,
            None => CallMessages::Keep,
        };
        let base = match &chosen {
            CallMessages::Abort => return CallMessages::Abort,
            CallMessages::Replace(messages) if !messages.is_empty() => messages.as_slice(),
            CallMessages::Keep | CallMessages::Replace(_) => assembled,
        };
        let input = BeforeCall {
            call: index(call),
            shape: shape(base),
            excerpts: if self.plugin.excerpts {
                excerpts(base)
            } else {
                Vec::new()
            },
        };
        let decision = self
            .plugin
            .connector
            .before_call(input)
            .await
            .and_then(CallDecision::checked);
        match decision {
            Ok(CallDecision::Keep) => chosen,
            Ok(CallDecision::Append(text)) => {
                let mut messages = Vec::with_capacity(base.len().saturating_add(1));
                messages.extend_from_slice(base);
                messages.push(Message::user(format!("{PLUGIN_PREFIX}{text}")));
                CallMessages::Replace(messages)
            }
            Ok(CallDecision::Abort) | Err(_) => CallMessages::Abort,
        }
    }

    async fn rejected(&self, call: ModelCallIndex, error: &ProviderError) -> Option<String> {
        match &self.inner {
            Some(inner) => inner.rejected(call, error).await,
            None => None,
        }
    }

    fn imported_calls(&self, messages: &[Message]) -> Vec<ToolCallId> {
        self.inner
            .as_ref()
            .map(|inner| inner.imported_calls(messages))
            .unwrap_or_default()
    }

    fn verified_images(&self, messages: &[Message]) -> VerifiedAttachments {
        self.inner
            .as_ref()
            .map_or_else(VerifiedAttachments::none, |inner| inner.verified_images(messages))
    }

    fn restored_messages(&self, sent: &[Message], note: &str) -> Option<Vec<Message>> {
        self.inner
            .as_ref()
            .and_then(|inner| inner.restored_messages(sent, note))
    }

    fn repair(&self, error: &ProviderError, sent: &[Message]) -> Option<Vec<Message>> {
        self.inner.as_ref().and_then(|inner| inner.repair(error, sent))
    }

    async fn after_call(&self, report: &ModelCallReport<'_>) -> Option<String> {
        let shown = match &self.inner {
            Some(inner) => inner.after_call(report).await,
            None => None,
        };
        let notice = self
            .plugin
            .connector
            .after_call(AfterCall {
                call: index(report.call),
                model: report.model.clone(),
                usage: report.usage,
                replaced: report.replaced,
                reply_tool_calls: count(report.reply.tool_calls.len()),
            })
            .await
            .and_then(checked_notice)
            .ok()
            .flatten()
            .map(|text| format!("{PLUGIN_PREFIX}{text}"));
        match (shown, notice) {
            (Some(shown), Some(notice)) => Some(format!("{shown}; {notice}")),
            (shown, notice) => shown.or(notice),
        }
    }

    fn completed_messages(&self, messages: &[Message]) {
        if let Some(inner) = &self.inner {
            inner.completed_messages(messages);
        }
    }

    async fn after_step(&self, report: &ModelStepReport<'_>) -> Option<String> {
        match &self.inner {
            Some(inner) => inner.after_step(report).await,
            None => None,
        }
    }
}

const fn index(call: ModelCallIndex) -> CallIndex {
    CallIndex {
        turn: call.turn.get(),
        step: call.step,
        call: call.call.get(),
        attempt: call.attempt.get(),
    }
}

fn count(length: usize) -> u32 {
    u32::try_from(length).unwrap_or(u32::MAX)
}

fn shape(messages: &[Message]) -> ConversationShape {
    let of = |wanted: fn(&Message) -> bool| count(messages.iter().filter(|message| wanted(message)).count());
    let tool_calls = messages
        .iter()
        .map(|message| message.tool_calls().len())
        .fold(0, usize::saturating_add);
    let text_bytes = messages
        .iter()
        .filter_map(Message::content)
        .map(|text| u64::try_from(text.len()).unwrap_or(u64::MAX))
        .fold(0, u64::saturating_add);
    ConversationShape {
        messages: count(messages.len()),
        user_messages: of(|message| matches!(message, Message::User { .. })),
        assistant_messages: of(|message| matches!(message, Message::Assistant { .. })),
        tool_results: of(|message| matches!(message, Message::ToolResult { .. })),
        tool_calls: count(tool_calls),
        text_bytes,
    }
}

fn excerpts(messages: &[Message]) -> Vec<Excerpt> {
    let mut taken: Vec<Excerpt> = messages
        .iter()
        .rev()
        .filter_map(|message| {
            let role = match message {
                Message::User { .. } => ExcerptRole::User,
                Message::Assistant { .. } => ExcerptRole::Assistant,
                Message::ToolResult { .. } => ExcerptRole::ToolResult,
                Message::System { .. }
                | Message::PermissionFeedback { .. }
                | Message::ContextNote { .. }
                | Message::ContextSnapshot { .. }
                | Message::ExternalObservation { .. } => return None,
            };
            Some(Excerpt {
                role,
                text: prefix(message.content()?),
            })
        })
        .take(MAX_EXCERPTS)
        .collect();
    taken.reverse();
    taken
}

fn prefix(text: &str) -> String {
    let mut end = text.len().min(MAX_EXCERPT_BYTES);
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text.get(..end).unwrap_or_default().to_owned()
}
