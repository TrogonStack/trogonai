//! Application callbacks assembled at the interactive composition root.
//!
//! Agent and session runtimes expose typed contracts. This module supplies the application effects
//! those contracts require without introducing dependencies from lower crates back to rendering,
//! background work, or subagents.

use async_trait::async_trait;
use trogonai_harness_agent::assistant_stream::{SemanticPresentationSink, TurnProgressSink};
use trogonai_harness_agent::prompt_queue::{SkillBinding, SkillDisplaySpan};
use trogonai_harness_agent::runtime_deps::{TextEmission, TextEmitter};
use trogonai_harness_agent::tool_presentation::{LifecycleDeliveryFailedError, ToolLifecycleSink};
use trogonai_harness_agent::worker_event::WorkerEvent;
use trogonai_harness_contracts::permission::SessionGrant;
use trogonai_harness_interaction::app_callbacks::{AppCallbackHandler, CallbackUsage};
use trogonai_harness_interaction::app_worker_runtime::{AssistantTextDrainResult, WorkerEventHandler};
use trogonai_harness_output::tool_activity::{LifecycleSnapshot, LifecycleTransition, ToolPresentationRecord};
use trogonai_harness_text::DiffEntryPayload;
use trogonai_harness_text::markdown_payload::{CodeBlockPayload, TablePayload};
use trogonai_harness_text::markdown_stream::Event as PresentationEvent;
use trogonai_harness_tooling::Stream;
use trogonai_harness_types::{
    FinishedPrompt, SemanticNotice, ToolLifecycleEvent, ToolLifecycleId, TurnId, TurnPhaseUpdate, TurnTokens, UserTurn,
};

/// The concrete application effects used by [`Bindings`].
///
/// The trait is deliberately about effects, not application fields.
pub trait CallbackApplication {
    /// Error returned when an event or surface effect cannot be delivered.
    type Error;

    /// Whether command output arriving now belongs to a cancelled turn.
    fn command_output_cancelled(&self) -> bool;

    /// Queues one owned worker event.
    fn push_worker_event(&self, event: WorkerEvent) -> Result<(), Self::Error>;

    /// The turn that owns progress arriving from a tool.
    fn active_turn_id(&self) -> Option<TurnId>;

    /// Observes a callback failure from a producer that cannot accept errors.
    fn handle_delivery_error(&self, error: Self::Error);

    /// Current lifecycle presentation state.
    fn lifecycle_snapshot(&self) -> LifecycleSnapshot;

    /// Finds one lifecycle presentation record.
    fn lifecycle_record(&self, id: &ToolLifecycleId) -> Option<ToolPresentationRecord>;

    /// Applies one lifecycle event.
    fn apply_tool_lifecycle(&self, event: ToolLifecycleEvent) -> Result<LifecycleTransition, Self::Error>;

    /// Settles lifecycle bookkeeping after one detached worker batch.
    fn finish_tool_lifecycle_batch(&self) -> Result<(), Self::Error>;

    /// Draws a submitted prompt.
    fn write_user_prompt(&self, prompt: UserTurn) -> Result<(), Self::Error>;

    /// Draws a submitted prompt with its skill mentions.
    fn write_user_prompt_with_skill_bindings(
        &self,
        prompt: UserTurn,
        skill_bindings: &[SkillBinding],
        skill_display_spans: &[SkillDisplaySpan],
    ) -> Result<(), Self::Error> {
        let _ = (skill_bindings, skill_display_spans);
        self.write_user_prompt(prompt)
    }

    /// Enqueues rendered assistant text into the pacer.
    fn append_assistant_text(&self, text: &str) -> Result<(), Self::Error>;

    /// Takes ownership of a table presentation.
    fn append_assistant_table(&self, table: TablePayload) -> Result<(), Self::Error> {
        drop(table);
        Ok(())
    }

    /// Takes ownership of a code-block presentation.
    fn append_assistant_code_block(&self, block: CodeBlockPayload) -> Result<(), Self::Error> {
        drop(block);
        Ok(())
    }

    /// Draws a thematic break when the surface supports one.
    fn append_assistant_thematic_rule(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Flushes paced assistant text at a semantic boundary.
    fn drain_assistant_text(&self) -> Result<AssistantTextDrainResult, Self::Error>;

    /// Opens the current model picker when the surface has one.
    fn open_model_picker(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Writes a semantic notice.
    fn write_notice(&self, notice: SemanticNotice) -> Result<(), Self::Error>;
    /// Delivers a request failure that may have no turn outcome.
    fn write_error_notice(&self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.write_notice(notice)
    }

    /// Writes command output against its lifecycle.
    fn write_command_output(
        &self,
        lifecycle_id: Option<ToolLifecycleId>,
        stream: Stream,
        text: &str,
    ) -> Result<(), Self::Error>;

    /// Closes command output against its lifecycle.
    fn finish_command_output(&self, lifecycle_id: Option<ToolLifecycleId>) -> Result<(), Self::Error>;

    /// Registers and draws an owned diff.
    fn register_diff(&self, diff: DiffEntryPayload) -> Result<(), Self::Error>;

    /// Appends a completed prompt, including summary and snapshot ownership.
    fn append_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), Self::Error>;

    /// Makes a grant available to the rest of the session.
    fn allow_session_grant(&self, grant: SessionGrant) -> Result<(), Self::Error>;
}

/// Callback composition for one application.
///
/// The adapter owns usage counters because they describe the turn-side
/// callback context, not durable application state. Callers read [`Self::usage`]
/// when they build the finished turn.
pub struct Bindings<'app, A> {
    app: &'app A,
    usage: CallbackUsage,
}

impl<'app, A> Bindings<'app, A> {
    /// Binds all callbacks to one application value.
    #[must_use]
    pub const fn new(app: &'app A) -> Self {
        Self {
            app,
            usage: CallbackUsage {
                input_tokens: 0,
                output_tokens: 0,
                web_search_requests: 0,
            },
        }
    }

    /// Latest outer token totals and accumulated provider-search count.
    #[must_use]
    pub const fn usage(&self) -> CallbackUsage {
        self.usage
    }

    /// Queues an arbitrary event, preserving its owned payload.
    pub fn push_event(&self, event: WorkerEvent) -> Result<(), A::Error>
    where
        A: CallbackApplication,
    {
        self.app.push_worker_event(event)
    }

    /// Queues rendered or operational text and deliberately ignores source
    /// text, which is retained by the agent's own answer accumulator.
    pub fn push_text(&self, emission: TextEmission) -> Result<(), A::Error>
    where
        A: CallbackApplication,
    {
        match emission {
            TextEmission::AssistantStarted | TextEmission::AssistantSource(_) => Ok(()),
            TextEmission::AssistantRendered(text) | TextEmission::Operational(text) => self.push_event(
                WorkerEvent::AssistantPresentation(Box::new(PresentationEvent::Text(text))),
            ),
        }
    }

    /// Queues the terminal lifecycle boundary for a turn.
    pub fn finalize_turn(
        &self,
        turn: TurnId,
        outcome: trogonai_harness_types::TurnPresentationOutcome,
    ) -> Result<(), A::Error>
    where
        A: CallbackApplication,
    {
        self.push_event(WorkerEvent::ToolLifecycle(Box::new(ToolLifecycleEvent::TurnFinished(
            trogonai_harness_types::TurnFinished { turn, outcome },
        ))))
    }

    /// Queues a route-recovery status.
    pub fn push_route_recovery_status(
        &self,
        status: trogonai_harness_types::RouteRecoveryStatus,
    ) -> Result<(), A::Error>
    where
        A: CallbackApplication,
    {
        self.push_event(WorkerEvent::RouteRecoveryStatus(Box::new(status)))
    }

    /// Clears the route-recovery status.
    pub fn clear_route_recovery_status(&self) -> Result<(), A::Error>
    where
        A: CallbackApplication,
    {
        self.push_event(WorkerEvent::ClearRouteRecoveryStatus)
    }
}

impl<A: CallbackApplication> AppCallbackHandler for Bindings<'_, A> {
    type Error = A::Error;
    type CommandStream = Stream;

    fn command_output_cancelled(&self) -> bool {
        self.app.command_output_cancelled()
    }

    fn push_command_output(
        &mut self,
        lifecycle_id: Option<&ToolLifecycleId>,
        stream: Self::CommandStream,
        chunk: &str,
    ) -> Result<(), Self::Error> {
        self.push_event(WorkerEvent::CommandOutput(
            trogonai_harness_agent::prompt_queue::CommandOutputChunk {
                lifecycle_id: lifecycle_id.cloned(),
                stream,
                text: chunk.to_owned(),
            },
        ))
    }

    fn callback_usage(&mut self) -> &mut CallbackUsage {
        &mut self.usage
    }

    fn push_semantic_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.push_event(WorkerEvent::SemanticNotice(Box::new(notice)))
    }

    fn active_turn_id(&self) -> Option<TurnId> {
        self.app.active_turn_id()
    }

    fn push_tool_lifecycle(&mut self, event: ToolLifecycleEvent) -> Result<(), Self::Error> {
        self.push_event(WorkerEvent::ToolLifecycle(Box::new(event)))
    }

    fn handle_delivery_error(&mut self, error: Self::Error) {
        self.app.handle_delivery_error(error);
    }
}

impl<A: CallbackApplication> WorkerEventHandler for Bindings<'_, A> {
    type Error = A::Error;
    type SkillBinding = SkillBinding;
    type SkillDisplaySpan = SkillDisplaySpan;
    type Table = TablePayload;
    type CodeBlock = CodeBlockPayload;
    type CommandStream = Stream;
    type Diff = DiffEntryPayload;
    type SessionGrant = SessionGrant;
    type LifecycleSnapshot = LifecycleSnapshot;
    type LifecycleRecord = ToolPresentationRecord;
    type LifecycleTransition = LifecycleTransition;

    fn lifecycle_snapshot(&self) -> Self::LifecycleSnapshot {
        self.app.lifecycle_snapshot()
    }

    fn lifecycle_record(&self, id: &ToolLifecycleId) -> Option<Self::LifecycleRecord> {
        self.app.lifecycle_record(id)
    }

    fn apply_tool_lifecycle(&mut self, event: ToolLifecycleEvent) -> Result<Self::LifecycleTransition, Self::Error> {
        self.app.apply_tool_lifecycle(event)
    }

    fn finish_tool_lifecycle_batch(&mut self) -> Result<(), Self::Error> {
        self.app.finish_tool_lifecycle_batch()
    }

    fn write_user_prompt(&mut self, prompt: UserTurn) -> Result<(), Self::Error> {
        self.app.write_user_prompt(prompt)
    }

    fn write_user_prompt_with_skill_bindings(
        &mut self,
        prompt: UserTurn,
        skill_bindings: &[Self::SkillBinding],
        skill_display_spans: &[Self::SkillDisplaySpan],
    ) -> Result<(), Self::Error> {
        self.app
            .write_user_prompt_with_skill_bindings(prompt, skill_bindings, skill_display_spans)
    }

    fn append_text(&mut self, text: &str) -> Result<(), Self::Error> {
        self.app.append_assistant_text(text)
    }

    fn append_table(&mut self, table: Self::Table) -> Result<(), Self::Error> {
        self.app.append_assistant_table(table)
    }

    fn append_code_block(&mut self, block: Self::CodeBlock) -> Result<(), Self::Error> {
        self.app.append_assistant_code_block(block)
    }

    fn append_thematic_rule(&mut self) -> Result<(), Self::Error> {
        self.app.append_assistant_thematic_rule()
    }

    fn drain_assistant_text(&mut self) -> Result<AssistantTextDrainResult, Self::Error> {
        self.app.drain_assistant_text()
    }

    fn open_model_picker(&mut self) -> Result<(), Self::Error> {
        self.app.open_model_picker()
    }

    fn semantic_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.app.write_notice(notice)
    }

    fn command_output(
        &mut self,
        lifecycle_id: Option<ToolLifecycleId>,
        stream: Self::CommandStream,
        text: &str,
    ) -> Result<(), Self::Error> {
        self.app.write_command_output(lifecycle_id, stream, text)
    }

    fn command_output_complete(&mut self, lifecycle_id: Option<ToolLifecycleId>) -> Result<(), Self::Error> {
        self.app.finish_command_output(lifecycle_id)
    }

    fn diff_block(&mut self, diff: Self::Diff) -> Result<(), Self::Error> {
        self.app.register_diff(diff)
    }

    fn append_history_turn(&mut self, prompt: FinishedPrompt) -> Result<(), Self::Error> {
        self.app.append_finished_prompt(prompt)
    }

    fn session_grant(&mut self, grant: Self::SessionGrant) -> Result<(), Self::Error> {
        self.app.allow_session_grant(grant)
    }

    fn error_text(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.app.write_error_notice(notice)
    }
}

impl<A: CallbackApplication> ToolLifecycleSink for Bindings<'_, A> {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        self.push_event(WorkerEvent::ToolLifecycle(Box::new(event)))
            .map_err(|_| LifecycleDeliveryFailedError)
    }
}

#[async_trait(?Send)]
impl<A: CallbackApplication + Sync> TextEmitter for Bindings<'_, A> {
    async fn push_text(&self, emission: TextEmission) {
        if let Err(error) = Bindings::push_text(self, emission) {
            self.app.handle_delivery_error(error);
        }
    }
}

#[async_trait]
impl<A: CallbackApplication + Sync> SemanticPresentationSink for Bindings<'_, A> {
    async fn table(&self, table: TablePayload) {
        if let Err(error) = self.push_event(WorkerEvent::AssistantPresentation(Box::new(PresentationEvent::Table(
            table,
        )))) {
            self.app.handle_delivery_error(error);
        }
    }

    async fn code_block(&self, block: CodeBlockPayload) {
        if let Err(error) = self.push_event(WorkerEvent::AssistantPresentation(Box::new(
            PresentationEvent::CodeBlock(block),
        ))) {
            self.app.handle_delivery_error(error);
        }
    }

    async fn thematic_rule(&self) {
        if let Err(error) = self.push_event(WorkerEvent::AssistantPresentation(Box::new(
            PresentationEvent::ThematicRule,
        ))) {
            self.app.handle_delivery_error(error);
        }
    }
}

#[async_trait]
impl<A: CallbackApplication + Sync> TurnProgressSink for Bindings<'_, A> {
    async fn phase(&self, update: TurnPhaseUpdate) {
        if let Err(error) = self.push_event(WorkerEvent::TurnPhaseUpdate(update)) {
            self.app.handle_delivery_error(error);
        }
    }

    async fn token_update(&self, tokens: TurnTokens) {
        if let Err(error) = self.push_event(WorkerEvent::TurnTokenUpdate(tokens)) {
            self.app.handle_delivery_error(error);
        }
    }
}

#[cfg(test)]
#[path = "app_callbacks_tests.rs"]
mod tests;
