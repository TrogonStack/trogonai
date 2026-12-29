//! One cooperative prompt turn against the host provider.
//!
//! The terminal has no worker thread. Each pass of the cooperative loop
//! starts a queued prompt or reads one more event from the turn already
//! open, then returns to the input pump. Cancelling between passes drops
//! the stream, which is how the host request is stopped.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use futures_util::{FutureExt, StreamExt};
use trogonai_harness_agent::context_contract::ContextTurnLease;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, StreamEvent, StreamProvider};
use trogonai_harness_types::history::InterruptedTerminalReason;
use trogonai_harness_types::{Disposition, ModelId, ProviderId, TurnId, UserTurn};

use crate::Runtime;
use crate::conversation::PreparedTurn;

use crate::host_provider::HostStreamProvider;
use crate::images::SubmittedImages;
use crate::rendering::feedback::{MAX_NOTICE_BYTES, MAX_STATUS_BYTES, block, line, now};

pub(crate) struct SessionTurns {
    model: RefCell<ModelId>,
    permission: RefCell<PermissionMode>,
    catalog: RefCell<Option<Vec<ModelId>>>,
    pending: RefCell<VecDeque<SubmittedPrompt>>,
    cancel: Cell<bool>,
    active: RefCell<Option<ActiveTurn>>,
    agent: RefCell<Option<crate::agent_turn::ActiveAgent>>,
}

struct ActiveTurn {
    stream: EventStream,
    user: UserTurn,
    assistant: String,
    model: ModelId,
    _context: ContextTurnLease,
}

pub(crate) struct SubmittedPrompt {
    pub text: String,
    pub images: SubmittedImages,
}

impl SessionTurns {
    pub(crate) fn new(model: ModelId, permission: PermissionMode) -> Self {
        Self {
            model: RefCell::new(model),
            permission: RefCell::new(permission),
            catalog: RefCell::new(None),
            pending: RefCell::new(VecDeque::new()),
            cancel: Cell::new(false),
            active: RefCell::new(None),
            agent: RefCell::new(None),
        }
    }

    pub(crate) fn model(&self) -> ModelId {
        self.model.borrow().clone()
    }

    pub(crate) fn set_model(&self, model: ModelId) {
        *self.model.borrow_mut() = model;
    }

    pub(crate) fn permission(&self) -> PermissionMode {
        *self.permission.borrow()
    }

    pub(crate) fn set_permission(&self, mode: PermissionMode) {
        *self.permission.borrow_mut() = mode;
    }

    pub(crate) fn admit(&self, prompt: &str, images: SubmittedImages) {
        self.pending.borrow_mut().push_back(SubmittedPrompt {
            text: prompt.to_owned(),
            images,
        });
    }

    pub(crate) fn cancel(&self) {
        self.cancel.set(true);
        if let Some(agent) = self.agent.borrow().as_ref() {
            agent.cancel.cancel();
        }
    }

    pub(crate) fn busy(&self) -> bool {
        self.agent.borrow().is_some() || self.active.borrow().is_some() || !self.pending.borrow().is_empty()
    }

    pub(crate) fn provider_label(&self, provider: ProviderId) -> Option<String> {
        match provider {
            ProviderId::Gateway => Some(self.model.borrow().to_string()),
            ProviderId::Codex | ProviderId::Grok | ProviderId::Configured(_) => None,
        }
    }

    pub(crate) fn completions(&self, query: &str, limit: usize) -> Vec<ModelId> {
        self.ensure_catalog();
        let catalog = self.catalog.borrow();
        let Some(catalog) = catalog.as_ref() else {
            return Vec::new();
        };
        catalog
            .iter()
            .filter(|model| query.is_empty() || model.as_str().contains(query))
            .take(limit)
            .cloned()
            .collect()
    }

    pub(crate) fn catalog_model(&self, model: &str) -> Option<ModelId> {
        self.ensure_catalog();
        self.catalog
            .borrow()
            .as_ref()?
            .iter()
            .find(|candidate| candidate.as_str() == model)
            .cloned()
    }

    pub(crate) fn settle_interrupted(
        &self,
        runtime: &Runtime,
        reason: InterruptedTerminalReason,
    ) -> Result<(), String> {
        self.pending.borrow_mut().clear();
        let agent = self.agent.borrow_mut().take();
        if let Some(agent) = agent {
            agent.cancel.cancel();
            let settled = wit_bindgen::rt::async_support::block_on(agent.future);
            runtime.rendering.borrow_mut().end_turn(true);
            settled?;
        }
        runtime.rendering.borrow_mut().end_turn(true);
        runtime.interaction.clear();
        self.cancel.set(false);
        if let Some(active) = self.active.borrow_mut().take() {
            let ActiveTurn {
                stream,
                user,
                assistant,
                _context,
                ..
            } = active;
            drop(stream);
            runtime.commit_interrupted_turn(user, assistant, reason)?;
        }
        Ok(())
    }

    /// Advances a bounded group of ready events before returning to input.
    pub(crate) async fn advance(&self, runtime: &Runtime) -> Result<(), String> {
        let result = self.advance_turn(runtime).await;
        self.sync_status(runtime);
        result
    }

    fn sync_status(&self, runtime: &Runtime) {
        let agent = self.agent.borrow();
        let running = agent.is_some() || self.active.borrow().is_some();
        let waiting = runtime.interaction.waiting();
        let queued = self.pending.borrow().len();
        let mut rendering = runtime.rendering.borrow_mut();
        if let Some(agent) = agent.as_ref() {
            agent.mailbox.drain(&mut rendering, agent.cancel.is_cancelled());
        }
        if !running {
            rendering.end_turn(false);
        }
        rendering.tick(
            now(runtime.clock.as_ref()),
            trogonai_harness_host::Clock::elapsed(runtime.clock.as_ref()),
            queued,
            waiting,
        );
    }

    fn begin_status(runtime: &Runtime) {
        runtime.rendering.borrow_mut().begin_turn(
            TurnId::new(runtime.next_context_turn.get()),
            now(runtime.clock.as_ref()),
        );
    }

    async fn advance_turn(&self, runtime: &Runtime) -> Result<(), String> {
        if self.agent.borrow().is_some() {
            self.cancel.set(false);
            return self.advance_agent(runtime);
        }
        if self.cancel.replace(false) {
            let busy = self.busy();
            self.settle_interrupted(runtime, InterruptedTerminalReason::Cancelled)?;
            if busy {
                runtime.write_transcript_block("cancelled")?;
            }
            return Ok(());
        }
        if self.active.borrow().is_none() {
            let Some(prompt) = self.pending.borrow_mut().pop_front() else {
                return Ok(());
            };
            let child_available = runtime.child_host_available().await?;
            let prepared = runtime.prepare_turn(&self.model(), prompt).await?;
            // Any tool at all, the host's own, a child host, or the host's MCP
            // tools, makes this a turn the agent drives; with none it is a
            // plain exchange with the model.
            if !runtime.host_definitions.is_empty() || child_available || runtime.mcp.is_some() {
                runtime
                    .rendering
                    .borrow_mut()
                    .transcript
                    .append_user_turn_owned(prepared.user.clone());
                let owner = runtime
                    .self_handle
                    .borrow()
                    .upgrade()
                    .ok_or_else(|| "terminal runtime owner is unavailable".to_owned())?;
                Self::begin_status(runtime);
                *self.agent.borrow_mut() = Some(crate::agent_turn::ActiveAgent::start(owner, prepared));
                return self.advance_agent(runtime);
            }
            let PreparedTurn { request, user, context } = prepared;
            let model = request.model.clone();
            let stream = match HostStreamProvider.stream(request).await {
                Ok(stream) => stream,
                Err(error) => {
                    runtime.commit_interrupted_turn(user, String::new(), InterruptedTerminalReason::Failed)?;
                    return runtime.write_transcript_block(&failure_notice(&error));
                }
            };
            runtime
                .rendering
                .borrow_mut()
                .transcript
                .append_user_turn_owned(user.clone());
            Self::begin_status(runtime);
            *self.active.borrow_mut() = Some(ActiveTurn {
                stream,
                user,
                assistant: String::new(),
                model,
                _context: context,
            });
        }
        let mut active = self.active.borrow_mut().take().expect("a turn was just opened");
        for _ in 0..16 {
            let Some(event) = active.stream.next().now_or_never() else {
                *self.active.borrow_mut() = Some(active);
                return Ok(());
            };
            match event {
                Some(Ok(StreamEvent::Content(chunk))) => {
                    if active.assistant.len().saturating_add(chunk.len()) > crate::constants::MAX_SESSION_BYTES {
                        runtime.commit_interrupted_turn(
                            active.user,
                            active.assistant,
                            InterruptedTerminalReason::Failed,
                        )?;
                        return Err("the response exceeds the session byte limit".to_owned());
                    }
                    active.assistant.push_str(&chunk);
                    if !chunk.is_empty() {
                        let mut rendering = runtime.rendering.borrow_mut();
                        rendering.note_generating();
                        rendering.transcript.stream_assistant_chunk(chunk.as_bytes());
                    }
                }
                Some(Ok(StreamEvent::Reasoning(_) | StreamEvent::ToolArguments { .. })) => {}
                Some(Ok(StreamEvent::ToolCallStarted { name, .. })) => {
                    runtime.write_transcript_block(&line(&format!("tool: {}", name.as_str()), MAX_STATUS_BYTES))?;
                }
                Some(Ok(StreamEvent::Finished(mut completion))) => {
                    if active.assistant.is_empty() {
                        if let Some(content) = completion.content.take() {
                            if content.len() > crate::constants::MAX_SESSION_BYTES {
                                runtime.commit_interrupted_turn(
                                    active.user,
                                    active.assistant,
                                    InterruptedTerminalReason::Failed,
                                )?;
                                return Err("the response exceeds the session byte limit".to_owned());
                            }
                            runtime
                                .rendering
                                .borrow_mut()
                                .transcript
                                .stream_assistant_chunk(content.as_bytes());
                            active.assistant = content;
                        } else {
                            runtime.write_transcript_block("(no answer)")?;
                        }
                    }
                    if completion.tool_calls.is_empty()
                        && matches!(
                            completion.disposition(),
                            Disposition::Completed | Disposition::LengthLimited
                        )
                    {
                        runtime.commit_completed_turn(active.user, active.assistant, active.model, &completion)?;
                    } else {
                        runtime.commit_interrupted_turn(
                            active.user,
                            active.assistant,
                            InterruptedTerminalReason::Failed,
                        )?;
                    }
                    return Ok(());
                }
                Some(Err(error)) => {
                    runtime.commit_interrupted_turn(
                        active.user,
                        active.assistant,
                        InterruptedTerminalReason::Failed,
                    )?;
                    return runtime.write_transcript_block(&failure_notice(&error));
                }
                None => {
                    runtime.commit_interrupted_turn(
                        active.user,
                        active.assistant,
                        InterruptedTerminalReason::Failed,
                    )?;
                    return runtime
                        .write_transcript_block("request failed: the provider stream ended before completion");
                }
            }
        }
        *self.active.borrow_mut() = Some(active);
        Ok(())
    }

    fn advance_agent(&self, runtime: &Runtime) -> Result<(), String> {
        let mut agent = self.agent.borrow_mut().take().expect("active agent");
        match agent.future.as_mut().now_or_never() {
            None => {
                *self.agent.borrow_mut() = Some(agent);
                Ok(())
            }
            Some(result) => {
                runtime.rendering.borrow_mut().end_turn(agent.cancel.is_cancelled());
                if agent.cancel.is_cancelled() {
                    self.pending.borrow_mut().clear();
                    runtime.write_transcript_block("cancelled")?;
                }
                runtime.interaction.clear();
                result.or_else(|error| runtime.write_transcript_block(&request_failed(&error)))
            }
        }
    }

    fn ensure_catalog(&self) {
        if self.catalog.borrow().is_some() {
            return;
        }
        let loaded = wit_bindgen::rt::async_support::block_on(HostStreamProvider.models());
        *self.catalog.borrow_mut() = Some(loaded.unwrap_or_default());
    }
}

pub(crate) fn failure_notice(error: &ProviderError) -> String {
    request_failed(&error.to_string())
}

fn request_failed(error: &str) -> String {
    block(&format!("request failed: {error}"), MAX_NOTICE_BYTES)
}

#[cfg(test)]
mod tests;
