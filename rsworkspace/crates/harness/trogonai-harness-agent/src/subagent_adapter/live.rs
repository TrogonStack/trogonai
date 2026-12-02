//! What a child shows of a turn while the turn is still running.
//!
//! So the receiver here holds that field and nothing else. A child's live
//! record is presentation: a turn that has nobody watching it drops what it is
//! given, and none of these seams can fail the turn, because the work they
//! describe has already happened by the time they are called.

use std::cell::RefCell;
use std::path::Path;

use async_trait::async_trait;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_gateway::error_message;
use trogonai_harness_mcp::access_policy::{View, authority_generation};
use trogonai_harness_mcp::runtime::{LiveViewProvider, ResolvedLiveView, RuntimeError};
use trogonai_harness_session::durable_state::RecoveryCheckpoint;
use trogonai_harness_session::runtime::SessionRuntime;
use trogonai_harness_subagent::authority::AuthorityResolver;
use trogonai_harness_subagent::execution::capture::CommitError;
use trogonai_harness_subagent::execution::presentation::LivePresentationSink;
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_tooling::{LiveChunk, Stream};
use trogonai_harness_types::ToolLifecycleId;
use trogonai_harness_types::lifecycle::ToolLifecycleEvent;
use trogonai_harness_types::recovery::{RouteRecoveryStatus, RouteRecoveryStatusTone};
use trogonai_harness_types::{CredentialSource, HttpStatus, Message, SessionId};
use trogonai_harness_workspace::AccessScope;

use crate::context_contract::{ContextProvider, Interactivity, StaticContextInput, TransientContextInput};
use crate::execution_memory::mask_text_for_display;
use crate::prompt_queue::CommandOutputChunk;
use crate::runtime_deps::{
    CheckpointNotKeptError, CommandOutputSink, DiffBlockSink, HttpFailureSink, NoticeSink, PermissionFeedbackPublisher,
    RecoveryCheckpointStore, RouteRecoverySink, SurfaceContext, TextEmission, TextEmitter,
};
use crate::subagent_execution::turn_context::{self, TurnContext};
use crate::tool_presentation::{LifecycleDeliveryFailedError, ToolLifecycleSink};
use crate::turn_context::HostWorkspace;
use crate::worker_event::WorkerEvent;

use super::{catalog_addition, live_text};

/// Where a child's turn is shown while it runs.
///
/// The trait object carries no auto-trait bound because the seams this record answers carry
/// none: a child's turn is polled by one task and crosses no thread, which is what lets the
/// sink in the tree hold a `RefCell`.
pub struct LiveRecord<'turn> {
    sink: Option<&'turn dyn LivePresentationSink<WorkerEvent>>,
}

impl<'turn> LiveRecord<'turn> {
    /// A record that shows the turn to `sink`.
    #[must_use]
    pub const fn shown_to(sink: &'turn dyn LivePresentationSink<WorkerEvent>) -> Self {
        Self { sink: Some(sink) }
    }

    /// A record nobody is watching, which drops everything it is given.
    #[must_use]
    pub const fn unwatched() -> Self {
        Self { sink: None }
    }

    fn text(&self, text: &str) {
        if let Some(sink) = self.sink {
            sink.append_text(text);
        }
    }

    fn event(&self, event: &WorkerEvent) {
        if let Some(sink) = self.sink {
            sink.append_event(event);
        }
    }

    /// Shows one run of output from a command the child is running.
    pub fn push_output_chunk(&self, lifecycle: Option<&ToolLifecycleId>, stream: Stream, text: &str) {
        self.event(&WorkerEvent::CommandOutput(CommandOutputChunk {
            lifecycle_id: lifecycle.cloned(),
            stream,
            text: text.to_owned(),
        }));
    }

    /// Shows every run of output one read of a command produced.
    ///
    /// Decoding loses nothing on a child's path: a child runs with `interactive = false`, which
    /// selects the model-safe projection, and a chunk that is not valid UTF-8 is not
    /// model-safe, so it was already dropped before any watcher saw it.
    ///
    /// That holds because of a choice made elsewhere, not because of anything
    /// here: `run_command_tool.rs` picks the raw projection exactly when a run
    /// is interactive. Make a child interactive and the guarantee is gone,
    /// quietly, with every test still passing and undecodable bytes becoming
    /// replacement characters. Whoever makes that change owns this decode.
    pub fn push_output_chunks(&self, lifecycle: Option<&ToolLifecycleId>, chunks: &[LiveChunk]) {
        for chunk in chunks {
            self.push_output_chunk(lifecycle, chunk.stream, &String::from_utf8_lossy(&chunk.bytes));
        }
    }
}

#[async_trait(?Send)]
impl TextEmitter for LiveRecord<'_> {
    /// The choice of which emissions a child shows is
    /// [`crate::subagent_adapter::live_text`], so it is made once and this is
    /// the delivery.
    async fn push_text(&self, emission: TextEmission) {
        if let Some(text) = live_text(&emission) {
            self.text(text);
        }
    }
}

#[async_trait(?Send)]
impl NoticeSink for LiveRecord<'_> {
    /// A notice reaches a child's record as text rather than as an event. The
    /// reference has both spellings available on the turn and chose this one:
    /// a parent reading a child's record reads one stream, and a notice that
    /// arrived out of band would not be in it.
    async fn push_system(&self, text: &str) {
        self.text(text);
    }
}

#[async_trait(?Send)]
impl DiffBlockSink for LiveRecord<'_> {
    /// Rust drops what it owns, and the caller keeps what it lent.
    async fn push_diff_block(&self, entry: &DiffEntryPayload) {
        self.event(&WorkerEvent::DiffBlock(Box::new(entry.clone())));
    }
}

#[async_trait(?Send)]
impl CommandOutputSink for LiveRecord<'_> {
    /// # Errors
    ///
    /// Never. A live record takes what it is given or drops it, and the command
    /// whose output ended has already ended either way.
    async fn complete(&self, lifecycle: ToolLifecycleId) -> Result<(), LifecycleDeliveryFailedError> {
        self.event(&WorkerEvent::CommandOutputComplete(Some(lifecycle)));
        Ok(())
    }
}

impl ToolLifecycleSink for LiveRecord<'_> {
    /// # Errors
    ///
    /// Never, for the same reason [`LiveRecord::complete`] never fails.
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        self.event(&WorkerEvent::ToolLifecycle(Box::new(event)));
        Ok(())
    }
}

#[async_trait(?Send)]
impl RouteRecoverySink for LiveRecord<'_> {
    async fn show(&self, status: RouteRecoveryStatus) {
        self.event(&WorkerEvent::RouteRecoveryStatus(Box::new(status)));
    }

    async fn clear(&self) {
        self.event(&WorkerEvent::ClearRouteRecoveryStatus);
    }
}

#[async_trait(?Send)]
impl PermissionFeedbackPublisher for LiveRecord<'_> {
    /// Here the record keeps what it needs and the caller keeps its own line.
    async fn push_user_feedback(&self, text: &str) {
        self.event(&WorkerEvent::AppendUserFeedback(text.to_owned()));
    }
}

/// [`LiveRecord`], reached through [`TurnContext`] instead of a
/// [`LivePresentationSink`] handle.
///
/// [`run`](crate::subagent_adapter::run) drives a child's turn through
/// [`crate::turn_execution::run_prompt`], whose seams ask for `&dyn` handles
/// rather than a [`Context`](crate::subagent_adapter::context::Context). This
/// is that handle: it holds the same `RefCell` [`Context::turn`] does, borrows
/// it for exactly as long as one write takes, and drops the borrow before
/// returning, per the rule at [`Context::turn`]'s own doc comment. The bodies
/// below are otherwise identical to [`LiveRecord`]'s.
///
/// [`Context::turn`]: crate::subagent_adapter::context::Context::turn
#[derive(Clone, Copy)]
pub struct ChildLiveRecord<'call, 'session> {
    turn: &'call RefCell<&'call mut TurnContext<'session>>,
}

impl<'call, 'session> ChildLiveRecord<'call, 'session> {
    /// A record that shows `turn`'s own live presentation.
    #[must_use]
    pub const fn new(turn: &'call RefCell<&'call mut TurnContext<'session>>) -> Self {
        Self { turn }
    }
}

#[async_trait(?Send)]
impl TextEmitter for ChildLiveRecord<'_, '_> {
    async fn push_text(&self, emission: TextEmission) {
        if let Some(text) = live_text(&emission) {
            self.turn.borrow().append_live_text(text);
        }
    }
}

#[async_trait(?Send)]
impl NoticeSink for ChildLiveRecord<'_, '_> {
    async fn push_system(&self, text: &str) {
        self.turn.borrow().append_live_text(text);
    }
}

#[async_trait(?Send)]
impl RouteRecoverySink for ChildLiveRecord<'_, '_> {
    async fn show(&self, status: RouteRecoveryStatus) {
        // The line that ends recovery is the only account of which fault did.
        if status.tone() == RouteRecoveryStatusTone::Danger {
            self.turn
                .borrow()
                .set_failure_diagnostic(PROVIDER_FAILED, &status.label());
        }
        self.turn
            .borrow()
            .append_live_event(&WorkerEvent::RouteRecoveryStatus(Box::new(status)));
    }

    async fn clear(&self) {
        self.turn
            .borrow()
            .append_live_event(&WorkerEvent::ClearRouteRecoveryStatus);
    }
}

impl ToolLifecycleSink for ChildLiveRecord<'_, '_> {
    /// # Errors
    ///
    /// Never, for the same reason [`LiveRecord::push`](ToolLifecycleSink::push)
    /// never fails.
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        self.turn
            .borrow()
            .append_live_event(&WorkerEvent::ToolLifecycle(Box::new(event)));
        Ok(())
    }
}

#[async_trait(?Send)]
impl DiffBlockSink for ChildLiveRecord<'_, '_> {
    async fn push_diff_block(&self, entry: &DiffEntryPayload) {
        self.turn
            .borrow()
            .append_live_event(&WorkerEvent::DiffBlock(Box::new(entry.clone())));
    }
}

#[async_trait(?Send)]
impl CommandOutputSink for ChildLiveRecord<'_, '_> {
    /// # Errors
    ///
    /// Never, for the same reason [`LiveRecord::complete`] never fails.
    async fn complete(&self, lifecycle: ToolLifecycleId) -> Result<(), LifecycleDeliveryFailedError> {
        self.turn
            .borrow()
            .append_live_event(&WorkerEvent::CommandOutputComplete(Some(lifecycle)));
        Ok(())
    }
}

#[async_trait(?Send)]
impl PermissionFeedbackPublisher for ChildLiveRecord<'_, '_> {
    async fn push_user_feedback(&self, text: &str) {
        self.turn
            .borrow()
            .append_live_event(&WorkerEvent::AppendUserFeedback(text.to_owned()));
    }
}

/// What is true of a child's run while it is running.
///
/// They travel together because a briefing is written from all of them at once, and because the
/// alternative is nine parameters that only ever move as one.
#[derive(Clone, Copy)]
pub struct ChildRun<'turn> {
    /// Where the child's session is rooted.
    pub workspace_root: &'turn Path,
    /// The workspace an embedding host describes for itself, when there is one.
    pub host_workspace: Option<&'turn HostWorkspace>,
    /// What this child may reach beyond that root.
    pub access_scope: Option<&'turn AccessScope>,
    /// The mode the child was admitted under.
    pub permission_mode: PermissionMode,
    /// The sandbox backend that was asked for, before it is resolved.
    /// The session whose history says which commands were ever started here.
    pub session: &'turn SessionRuntime,
}

/// What a child says about itself before and during its own turn.
///
/// `context_contract::Registry` held one provider; a child's own
/// [`Config`](crate::subagent_adapter::context::Config) carries the providers
/// as a slice instead, so this asks each of them directly rather than through
/// that wrapper, per [`Config`](crate::subagent_adapter::context::Config)'s own
/// doc comment on `context_providers`.
pub struct ChildSurface<'turn> {
    context_providers: &'turn [&'turn dyn ContextProvider],
    project_context: &'turn str,
    catalog_view: Option<&'turn View>,
    notices: &'turn dyn NoticeSink,
    run: ChildRun<'turn>,
}

impl<'turn> ChildSurface<'turn> {
    /// The surface of a child admitted to `catalog_view`, briefed from
    /// `project_context`, saying what it has to say through `notices`.
    #[must_use]
    pub const fn new(
        context_providers: &'turn [&'turn dyn ContextProvider],
        project_context: &'turn str,
        catalog_view: Option<&'turn View>,
        notices: &'turn dyn NoticeSink,
        run: ChildRun<'turn>,
    ) -> Self {
        Self {
            context_providers,
            project_context,
            catalog_view,
            notices,
            run,
        }
    }
}

#[async_trait(?Send)]
impl SurfaceContext for ChildSurface<'_> {
    async fn append_fixed(&self, messages: &mut Vec<Message>) {
        let input = StaticContextInput {
            project_context: self.project_context,
            delivery: None,
        };
        for provider in self.context_providers {
            provider.append_static(&input, messages);
        }

        let addition = catalog_addition(self.catalog_view);
        if let Some(message) = addition.message {
            messages.push(message);
        }
        if let Some(notice) = addition.notice {
            self.notices.push_system(&notice).await;
        }
    }

    async fn append_current(&self, messages: &mut Vec<Message>) {
        let input = TransientContextInput {
            workspace_root: self.run.workspace_root,
            host_workspace: self.run.host_workspace,
            access_scope: self.run.access_scope,
            interactivity: Interactivity::Noninteractive,
            permission_mode: self.run.permission_mode,
            tracker: None,
            history: self.run.session.history(),
            stale_shell_handles: false,
        };
        for provider in self.context_providers {
            provider.append_transient(&input, messages).await;
        }
    }
}

use crate::subagent_adapter::constants::{NO_MCP_RUNTIME, PROVIDER_FAILED, PROVIDER_HTTP_ERROR};

/// Where a child writes down that the gateway refused one of its requests.
///
/// Here the turn is behind the adapter's cell, so the receiver holds the cell rather than the
/// turn, and the borrow lives for the one synchronous call it wraps.
pub struct ChildHttpFailures<'call, 'session> {
    turn: &'call RefCell<&'call mut TurnContext<'session>>,
}

impl<'call, 'session> ChildHttpFailures<'call, 'session> {
    /// Writes refusals into `turn`.
    #[must_use]
    pub const fn new(turn: &'call RefCell<&'call mut TurnContext<'session>>) -> Self {
        Self { turn }
    }
}

/// Composes what a refusal is written down as.
///
/// Masking runs over the formatted sentence rather than the raw body, because
/// the formatter is what decides which parts of the body survive into it, and
/// masking the body first would leave the formatter free to reintroduce a
/// secret from a field the mask had already cleaned.
fn refusal_detail(status: HttpStatus, detail: &str) -> String {
    mask_text_for_display(&error_message(status, detail))
}

#[async_trait(?Send)]
impl HttpFailureSink for ChildHttpFailures<'_, '_> {
    async fn push_http_error(&self, status: HttpStatus, detail: &str, _credential: Option<CredentialSource>) {
        self.turn
            .borrow()
            .set_failure_diagnostic(PROVIDER_HTTP_ERROR, &refusal_detail(status, detail));
    }
}

/// Where a child keeps the checkpoint that lets its turn be taken up again.
///
/// The turn reads its own clock instead, so nothing is passed through here, and the adapter
/// never has to invent a second clock that could disagree with the one the turn's other writes
/// are stamped with.
///
/// This is the one seam in this file that borrows the turn mutably across an
/// await. It is safe for the reason [`Context`](super::Context) states: the
/// await lands in `trogonai-harness-session`, which cannot name the adapter, so nothing
/// re-entrant can reach the cell while the guard is held.
pub struct ChildRecoveryCheckpoints<'call, 'session> {
    turn: &'call RefCell<&'call mut TurnContext<'session>>,
}

impl<'call, 'session> ChildRecoveryCheckpoints<'call, 'session> {
    /// Keeps checkpoints on `turn`.
    #[must_use]
    pub const fn new(turn: &'call RefCell<&'call mut TurnContext<'session>>) -> Self {
        Self { turn }
    }
}

/// Says why a checkpoint was not kept, in the words of whatever refused it.
///
/// The runtime cannot retry or repair this, so the only thing the report is
/// good for is being read, and a fixed sentence would lose which of the three
/// ways the write can fail actually happened.
fn checkpoint_refusal(error: &CommitError) -> CheckpointNotKeptError {
    CheckpointNotKeptError::new(error.to_string())
}

/// Answers, at the moment a call needs it, what the child can currently see of
/// MCP.
///
/// This holds only the two pieces [`turn_context::resolve_live_authority`]
/// reads off a [`TurnContext`], the resolver and the child id, copied out at
/// construction rather than the turn itself. Neither changes during a call, so
/// the view is still resolved fresh through the resolver on every call; what
/// changed is that the view no longer needs the turn's own `RefCell` to do it,
/// which is what let this type stop being the reason [`LiveViewProvider`]
/// could not require `Send + Sync`.
pub struct ChildLiveView<'call, 'session> {
    resolver: Option<&'call (dyn AuthorityResolver + 'session)>,
    child_id: Option<SessionId>,
}

impl<'call, 'session> ChildLiveView<'call, 'session> {
    /// Reads `turn`'s authority whenever it is asked.
    #[must_use]
    pub fn new(turn: &TurnContext<'session>) -> Self {
        Self {
            resolver: turn.live_authority(),
            child_id: turn.child_id().cloned(),
        }
    }
}

/// Shapes a resolved authority into what the MCP runtime asks for.
///
/// The two generations are the part of this that can be wrong: both are `u64`,
/// so exchanging them compiles, and they come from different places on purpose.
/// `authority_generation` is a hash over what can affect MCP access alone, so a
/// change that moves the tree without touching MCP leaves it where it was;
/// `action_authority_generation` is the whole child's authority, which the
/// precommit check on a final action needs.
fn resolved_view(view: Option<View>, action_authority_generation: u64) -> Result<ResolvedLiveView, RuntimeError> {
    let view = view.ok_or_else(|| RuntimeError::failed(NO_MCP_RUNTIME))?;
    Ok(ResolvedLiveView {
        authority_generation: authority_generation(&view).get(),
        view,
        action_authority_generation,
    })
}

#[async_trait(?Send)]
impl LiveViewProvider for ChildLiveView<'_, '_> {
    async fn resolve(&self) -> Result<ResolvedLiveView, RuntimeError> {
        let authority = turn_context::resolve_live_authority(self.resolver, self.child_id.as_ref())
            .await
            .map_err(|error| RuntimeError::failed(error.to_string()))?;
        let action_authority_generation = authority.generation();
        resolved_view(authority.into_mcp_view(), action_authority_generation)
    }
}

#[async_trait(?Send)]
impl RecoveryCheckpointStore for ChildRecoveryCheckpoints<'_, '_> {
    #[expect(
        clippy::await_holding_refcell_ref,
        reason = "`TurnContext::set_recovery_checkpoint` is an `async fn(&mut self)`, so the guard necessarily spans it; the await lands in `trogonai-harness-session`, which cannot name `Context`, so nothing re-entrant can reach the cell while it is held"
    )]
    async fn set(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        self.turn
            .borrow_mut()
            .set_recovery_checkpoint(checkpoint)
            .await
            .map_err(|error| checkpoint_refusal(&error))
    }

    #[expect(
        clippy::await_holding_refcell_ref,
        reason = "`TurnContext::clear_recovery_checkpoint` is an `async fn(&mut self)`, so the guard necessarily spans it; the await lands in `trogonai-harness-session`, which cannot name `Context`, so nothing re-entrant can reach the cell while it is held"
    )]
    async fn clear(&self) -> Result<(), CheckpointNotKeptError> {
        self.turn
            .borrow_mut()
            .clear_recovery_checkpoint()
            .await
            .map_err(|error| checkpoint_refusal(&error))
    }
}

#[cfg(test)]
mod tests;
