//! One live child session's turn, and everything that turn is allowed to do.
//!
//! The type is the boundary between a child's turn and the two records that
//! outlive it: the session it commits into, and the control record that says
//! what the child is currently allowed to do. Everything a turn may reach goes
//! through a field here, so a turn cannot widen its own authority by reaching
//! for a store directly.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Clock, Entropy, Timer};

use trogonai_harness_session::durable_state::RecoveryCheckpoint;
use trogonai_harness_session::event_log::{HistoryTurnCommitted, RecoveryCheckpointSet};
use trogonai_harness_session::loaded_writable::{LoadedWritableSession, SessionUpdate};
use trogonai_harness_session::log::Options;
use trogonai_harness_session::runtime::{InvalidContextHistoryStart, RestoredSession, SessionRuntime};
use trogonai_harness_session::turn::copy_work_id_to_turn;
use trogonai_harness_session::writable::{ChildCapabilityUnavailable, SessionHost};
use trogonai_harness_subagent::approval_persistence::DurableRegistry;
use trogonai_harness_subagent::approval_registry::Registry;
use trogonai_harness_subagent::authority::{AuthorityResolver, ResolveError, Snapshot};
use trogonai_harness_subagent::execution::capture::CommitError;
use trogonai_harness_subagent::execution::presentation::LivePresentationSink;
use trogonai_harness_subagent::text::CancellationReason;
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn,
};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{SessionId, TurnId, WorkId};

use crate::worker_event::WorkerEvent;
use crate::worker_runtime::WorkerRuntime;

pub mod writer;
use writer::TurnWriter;

pub mod permission;
pub mod prompter;

/// What a turn spent, as one value.
///
/// Nothing reads one without the other, and a commit that recorded what was sent but not what
/// came back would be a commit nobody wants, so they travel together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TurnUsage {
    /// Everything the session has sent, as of this turn.
    pub total_input_tokens: u64,
    /// Everything the session has been sent, as of this turn.
    pub total_output_tokens: u64,
}

/// What a write to the session needs from outside the turn.
#[derive(Debug, Clone, Copy)]
pub struct SessionWrite<'write> {
    /// How the session's log is written and when it is folded down.
    pub options: &'write Options,
    /// The handles the session reaches the machine through.
    pub host: &'write SessionHost<'write>,
}

/// A number no other turn has, for a turn that resumes nothing.
///
/// Never zero, which a recovery checkpoint cannot hold.
fn fresh_turn_id(entropy: &dyn Entropy) -> TurnId {
    let mut bytes = [0_u8; 8];
    entropy.fill(&mut bytes);
    TurnId::new(u64::from_be_bytes(bytes).max(1))
}

/// One live ordinary child session.
///
/// Never shared with the main session or a sibling child, and dropped as soon
/// as the child's queue goes idle.
///
/// All three are owned here, so the drop is the compiler's and `deinit` has nothing left to do.
pub struct TurnContext<'session> {
    runtime: SessionRuntime,
    worker: Rc<RefCell<WorkerRuntime>>,
    tracer: Arc<Tracer>,
    loaded: &'session mut dyn TurnWriter,
    session: SessionWrite<'session>,
    live_authority: Option<&'session dyn AuthorityResolver>,
    live_presentation: Option<&'session dyn LivePresentationSink<WorkerEvent>>,
    approval_registry: Option<&'session mut Registry<DurableRegistry<'session>>>,
    child_control: Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::ControlScope + 'session>>,
    child_communication: Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope + 'session>>,
    child_id: Option<SessionId>,
    turn_id: TurnId,
    active_work_id: Option<WorkId>,
    failure_diagnostic: OnceLock<CancellationReason>,
    committed: bool,
}

impl<'session> TurnContext<'session> {
    /// A turn over `loaded`, with the session restored as that record left it.
    ///
    /// Both arrive here in `session`, and the runtime is built from the same clock the turn's
    /// writes are stamped with rather than a second one handed in beside it.
    ///
    /// `tracer` must be the tracer `session.host` carries; see
    /// [`TurnContext::tracer`] for why the turn owns a handle to it rather than
    /// borrowing it, and for what a second one would do to the trace.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidContextHistoryStart`] when the record says a model was
    /// being shown a turn the stored history does not reach.
    pub fn new(
        loaded: &'session mut LoadedWritableSession,
        max_history_turns: usize,
        session: SessionWrite<'session>,
        tracer: Arc<Tracer>,
    ) -> Result<Self, InvalidContextHistoryStart> {
        Self::build(loaded, max_history_turns, session, tracer)
    }

    /// A turn with backend-issued persistence and child scopes.
    pub fn with_writer(
        writer: &'session mut dyn TurnWriter,
        max_history_turns: usize,
        session: SessionWrite<'session>,
        tracer: Arc<Tracer>,
        control: Box<dyn trogonai_harness_subagent::scheduler_persistence::ControlScope + 'session>,
        ledger: Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope + 'session>,
    ) -> Result<Self, InvalidContextHistoryStart> {
        Ok(Self::build(writer, max_history_turns, session, tracer)?.with_child_resources(control, ledger))
    }

    fn build(
        loaded: &'session mut dyn TurnWriter,
        max_history_turns: usize,
        session: SessionWrite<'session>,
        tracer: Arc<Tracer>,
    ) -> Result<Self, InvalidContextHistoryStart> {
        let mut runtime = SessionRuntime::new(max_history_turns);
        let restored = {
            let state = loaded.state();
            RestoredSession::new(state.conversation_language.clone(), state.history.turns().to_vec())
                .with_context_history_start(state.history.context_start())
                .with_permissions(state.permission_state.clone())
        };
        runtime.restore(restored)?;
        let mut turn_id = fresh_turn_id(session.host.entropy);
        if let Some(checkpoint) = &loaded.state().recovery_checkpoint {
            turn_id = TurnId::new(checkpoint.turn_id.get());
        }
        Ok(Self {
            turn_id,
            runtime,
            worker: Rc::new(RefCell::new(WorkerRuntime::new())),
            tracer,
            loaded,
            session,
            live_authority: None,
            live_presentation: None,
            approval_registry: None,
            child_control: None,
            child_communication: None,
            child_id: None,
            active_work_id: None,
            failure_diagnostic: OnceLock::new(),
            committed: false,
        })
    }

    /// Install backend-issued typed child resources for this turn.
    #[must_use]
    pub fn with_child_resources(
        mut self,
        control: Box<dyn trogonai_harness_subagent::scheduler_persistence::ControlScope + 'session>,
        communication: Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope + 'session>,
    ) -> Self {
        self.child_control = Some(control);
        self.child_communication = Some(communication);
        self
    }

    /// The child's saved premium latency choice.
    #[must_use]
    pub fn service_tier_preference(&self) -> trogonai_harness_types::service_tier::ServiceTierPreference {
        self.loaded.state().preferences.service_tier
    }

    /// The same turn, reading its authority from `resolver` rather than
    /// refusing every question about it.
    #[must_use]
    pub const fn with_live_authority(mut self, resolver: &'session dyn AuthorityResolver) -> Self {
        self.live_authority = Some(resolver);
        self
    }

    /// The same turn, showing what it is doing through `sink`.
    #[must_use]
    pub const fn with_live_presentation(mut self, sink: &'session dyn LivePresentationSink<WorkerEvent>) -> Self {
        self.live_presentation = Some(sink);
        self
    }

    /// The same turn, registering tool approvals through `registry` rather
    /// than refusing every request for one.
    #[must_use]
    pub fn with_approval_registry(mut self, registry: &'session mut Registry<DurableRegistry<'session>>) -> Self {
        self.approval_registry = Some(registry);
        self
    }

    /// The same turn, attached to `child_id`, whose authority it runs under.
    #[must_use]
    pub fn for_child(mut self, child_id: SessionId) -> Self {
        self.child_id = Some(child_id);
        self
    }

    /// The same turn, saying which queued piece of work it is running.
    #[must_use]
    pub fn running_work(mut self, work_id: WorkId) -> Self {
        self.active_work_id = Some(work_id);
        self
    }

    /// The child this turn runs as, when it was attached to one.
    ///
    /// `prepareParentTurnContext` returns no prepared context at all for it, and
    /// `resolveLiveAuthority` refuses. Collapsing the `None` here would move that decision out
    /// of the callers that are entitled to make it.
    #[must_use]
    pub const fn child_id(&self) -> Option<&SessionId> {
        self.child_id.as_ref()
    }

    /// The number this turn runs as.
    ///
    /// A turn that resumes a recovery checkpoint keeps the checkpoint's number, as a parent's
    /// turn does, so an MCP call it runs again keeps its idempotency key. Any other turn draws a
    /// random one. The queued work's id would not do: interrupted work can run again from the
    /// start under the same id, and its model may then give another call the same call id.
    #[must_use]
    pub const fn turn_id(&self) -> TurnId {
        self.turn_id
    }

    /// The resolver this turn reads its live authority through, when it has
    /// one.
    ///
    /// A [`crate::subagent_adapter::live::ChildLiveView`] copies this out at
    /// construction rather than holding the turn itself, so it can resolve
    /// fresh on every call without holding anything that keeps the turn from
    /// being `Send + Sync`.
    #[must_use]
    pub const fn live_authority(&self) -> Option<&'session dyn AuthorityResolver> {
        self.live_authority
    }

    /// Whether anything outside the runtime is deciding what this turn may run.
    #[must_use]
    pub const fn has_live_authority(&self) -> bool {
        self.live_authority.is_some() && self.child_id.is_some()
    }

    /// The queued work this turn is running, when it is running any.
    ///
    /// A default or an `unwrap_or` here would delete that check without deleting the code that
    /// looks like it.
    #[must_use]
    pub const fn active_work_id(&self) -> Option<&WorkId> {
        self.active_work_id.as_ref()
    }

    /// Keeps the first bounded, model-safe reason this turn stopped.
    ///
    /// First writer wins: a turn fails once, and whatever noticed first is what
    /// knows why. That is what the [`OnceLock`] is for, and it is also why the
    /// setter takes `&self`: a failure arrives through a shared reference, so a
    /// turn that is already borrowed elsewhere must still be able to say why it
    /// stopped. Publishing the reason durably belongs to the completion reducer
    /// rather than here.
    ///
    /// What a reason may contain is [`CancellationReason::diagnostic`]'s to
    /// decide, not this function's. Composing the string here and constructing
    /// the reason afterwards recorded nothing at all whenever the composed
    /// string overran the bound, because construction refuses rather than
    /// truncates; budgeting the detail first costs detail instead of the whole
    /// reason. `None` back from it means nothing worth recording survived, and
    /// an empty code with an unusable detail is exactly that case.
    pub fn set_failure_diagnostic(&self, code: &str, detail: &str) {
        let Some(reason) = CancellationReason::diagnostic(code, detail) else {
            return;
        };
        let _ = self.failure_diagnostic.set(reason);
    }

    /// Why this turn stopped, when anything has said.
    #[must_use]
    pub fn failure_diagnostic(&self) -> Option<&CancellationReason> {
        self.failure_diagnostic.get()
    }

    /// Where the child's tools are rooted: the workspace its session records.
    ///
    /// For a child sharing its parent's checkout that is the parent's root;
    /// for an isolated child it is its own worktree, which is the whole point
    /// of reading it here rather than from the host.
    #[must_use]
    pub fn workspace_root(&self) -> &trogonai_harness_session::WorkspaceRoot {
        &self.loaded.state().workspace_root
    }

    /// The session as this turn is building it up.
    pub const fn session_runtime(&mut self) -> &mut SessionRuntime {
        &mut self.runtime
    }

    /// The agent runtime this turn is being carried by.
    ///
    /// Shared rather than owned, because the registry's waiter has to reach the same runtime
    /// this turn is blocked inside: an answer arrives while the turn is suspended in `&mut
    /// self`, and waking it means calling
    /// [`WorkerRuntime::submit_permission_response_after_commit`] on the runtime the turn is
    /// waiting on, not on a copy.
    pub const fn worker_runtime(&self) -> &Rc<RefCell<WorkerRuntime>> {
        &self.worker
    }

    /// The trace this turn's writes are folded into.
    ///
    /// Owned rather than borrowed from [`SessionHost`], because a waiter handed
    /// to the approval registry outlives the borrow: the registry keeps it as
    /// `Rc<dyn ApprovalWaiter>`, which is `'static`, and both runtime calls a
    /// waiter makes take a `&Tracer`.
    ///
    /// It must be the same tracer `session.host` carries. [`Tracer`] is not
    /// [`Clone`] on purpose, because it hands out turn and step numbers from
    /// two counters, so a second one would number a second sequence of the same
    /// session's turns and the trace would read as two interleaved runs.
    pub const fn tracer(&self) -> &Arc<Tracer> {
        &self.tracer
    }

    /// The clock this turn's session was opened with.
    pub const fn clock(&self) -> &'session Arc<dyn Clock> {
        self.session.host.clock
    }

    /// The timer this turn's session was opened with.
    ///
    /// See [`Self::clock`] for why this returns `'session` rather than the
    /// reborrow's own, shorter lifetime.
    pub const fn timer(&self) -> &'session dyn Timer {
        self.session.host.timer
    }

    /// What was left of an interrupted turn, when the record kept any.
    #[must_use]
    pub fn snapshot_recovery_checkpoint(&self) -> Option<RecoveryCheckpoint> {
        self.loaded.state().recovery_checkpoint.clone()
    }

    /// The hold on this child's own files.
    ///
    /// # Errors
    ///
    /// Returns [`ChildCapabilityUnavailable`] when the session was opened
    /// without one.
    pub fn child_capability(
        &mut self,
    ) -> Result<Box<dyn trogonai_harness_subagent::scheduler_persistence::ControlScope + '_>, ChildCapabilityUnavailable>
    {
        if let Some(scope) = self.child_control.as_mut() {
            return Ok(Box::new(scope.as_mut()));
        }
        self.loaded.native_control()
    }

    fn child_ledger(
        &mut self,
    ) -> Result<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope + '_>, ChildCapabilityUnavailable>
    {
        if let Some(scope) = self.child_communication.as_mut() {
            return Ok(Box::new(scope.as_mut()));
        }
        self.loaded.native_ledger()
    }

    /// Shows `text` to whoever is watching this turn.
    ///
    /// Presentation only. Pressure on the live record never changes what the
    /// turn does; the bounded owner records that it truncated instead.
    pub fn append_live_text(&self, text: &str) {
        if let Some(sink) = self.live_presentation {
            sink.append_text(text);
        }
    }

    /// Shows `event` to whoever is watching this turn.
    ///
    /// Presentation only. The owner keeps a bounded clone, and the caller keeps
    /// the event it passed.
    pub fn append_live_event(&self, event: &WorkerEvent) {
        if let Some(sink) = self.live_presentation {
            sink.append_event(event);
        }
    }

    /// What this turn's child may do right now.
    ///
    /// Resolved again on every call rather than read from the copy taken at
    /// admission, because a manager can revoke a grant between two tool calls
    /// of one turn.
    ///
    /// # Errors
    ///
    /// [`ResolveError::HostAuthorityUnavailable`] when no resolver was
    /// installed, [`ResolveError::ChildNotAttached`] when this turn has no
    /// child, and otherwise whatever the walk itself ran into.
    pub async fn resolve_live_authority(&self) -> Result<Snapshot, ResolveError> {
        resolve_live_authority(self.live_authority, self.child_id.as_ref()).await
    }

    /// Whether this turn has written its result down.
    ///
    /// That is the whole reason this is visible rather than private to
    /// [`TurnContext::commit`]'s own second-attempt guard.
    #[must_use]
    pub const fn committed(&self) -> bool {
        self.committed
    }

    /// Writes this turn down as part of `work_id` and closes it.
    ///
    /// Until the first reply receipt, `usage` replaces the session's cumulative
    /// compatibility counters. Those counters survive replay without claiming
    /// provider billing evidence. Unique later receipts add their reported
    /// counts; after a receipt exists, commit counters are ignored. Producers
    /// must not later submit receipts for replies already included in the
    /// compatibility counters: aggregate counts cannot identify overlap.
    ///
    /// A turn commits once. The second attempt is refused rather than writing a
    /// second frame for work that already has one.
    ///
    /// The stamp is read from the turn's own clock, for the reason recorded on
    /// [`TurnContext::set_recovery_checkpoint`]. Nothing in the types says those are the same
    /// object, and a turn whose frame and whose checkpoint were stamped by two different clocks
    /// reads back as reordered history long after the code that did it is out of view. One
    /// provenance for the moment, held by the writer.
    ///
    /// # Errors
    ///
    /// See [`CommitError`]. [`CommitError::SessionCommitFailed`] also covers a
    /// clock reading before the epoch, since a write that cannot be stamped
    /// cannot be made.
    pub async fn commit(&mut self, work_id: &WorkId, turn: HistoryTurn, usage: TurnUsage) -> Result<(), CommitError> {
        if self.committed {
            return Err(CommitError::TurnAlreadyCommitted);
        }
        let session = self.session;
        let timestamp =
            UnixMillis::from_system_time(session.host.clock.now()).ok_or(CommitError::SessionCommitFailed)?;
        let mut committed_turn = turn;
        copy_work_id_to_turn(&mut committed_turn, work_id).map_err(|_| CommitError::InvalidWorkId)?;
        self.runtime.append_history_entry(committed_turn.clone());
        self.loaded
            .prepare_history_turn_for_commit(&mut committed_turn)
            .await
            .map_err(|_| CommitError::SessionCommitFailed)?;
        self.loaded
            .append_event(
                SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
                    conversation_language: self.runtime.conversation_language().clone(),
                    total_input_tokens: usage.total_input_tokens,
                    total_output_tokens: usage.total_output_tokens,
                    work_id: Some(work_id.clone()),
                    turn: committed_turn,
                }),
                timestamp.as_millis(),
                &self.tracer,
            )
            .await
            .map_err(|_| CommitError::SessionCommitFailed)?;
        self.committed = true;
        Ok(())
    }

    /// Persists a completed child reply before its ordinary history turn commits.
    pub async fn record_reply_usage(
        &mut self,
        reply: trogonai_harness_session::reply_usage::ReplyUsage,
    ) -> Result<(), crate::runtime_deps::UsagePersistenceError> {
        let now = UnixMillis::from_system_time(self.session.host.clock.now())
            .ok_or(crate::runtime_deps::UsagePersistenceError::Unavailable)?;
        self.loaded
            .append_event(SessionUpdate::ReplyUsageRecorded(reply), now.as_millis(), &self.tracer)
            .await
            .map_err(|_| crate::runtime_deps::UsagePersistenceError::Unavailable)?;
        Ok(())
    }

    /// Mints a reply receipt under this child's own host entropy.
    pub fn new_reply_usage_id(&self) -> trogonai_harness_session::event_log::EventIdentifier {
        trogonai_harness_session::event_log::EventIdentifier::generate(self.session.host.entropy)
    }

    /// Records what is left of this turn, so a later run can pick it up.
    ///
    /// A checkpoint too large to write as one frame is written as a whole-state
    /// replacement instead, because the point of a checkpoint is that it is
    /// there, not that it was cheap.
    ///
    /// There is exactly one right answer for it, the clock the turn's other writes are stamped
    /// with, so a parameter could only ever carry a wrong one; an adapter holding a
    /// `TurnContext` cannot reach that clock and would have had to invent a second.
    ///
    /// # Errors
    ///
    /// [`CommitError::SessionCommitFailed`] when neither the frame nor the
    /// replacement could be written, and when the clock reads before the epoch,
    /// since a write that cannot be stamped cannot be made.
    pub async fn set_recovery_checkpoint(&mut self, checkpoint: RecoveryCheckpoint) -> Result<(), CommitError> {
        let session = self.session;
        let timestamp =
            UnixMillis::from_system_time(session.host.clock.now()).ok_or(CommitError::SessionCommitFailed)?;
        self.loaded
            .append_event(
                SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet {
                    checkpoint: checkpoint.clone(),
                }),
                timestamp.as_millis(),
                &self.tracer,
            )
            .await
            .map_err(|_| CommitError::SessionCommitFailed)?;
        Ok(())
    }

    /// Clears the durable checkpoint when a turn can never recover.
    pub async fn clear_recovery_checkpoint(&mut self) -> Result<(), CommitError> {
        if self.loaded.state().recovery_checkpoint.is_none() {
            return Ok(());
        }
        let timestamp =
            UnixMillis::from_system_time(self.session.host.clock.now()).ok_or(CommitError::SessionCommitFailed)?;
        self.loaded
            .append_event(
                SessionUpdate::RecoveryCheckpointCleared,
                timestamp.as_millis(),
                &self.tracer,
            )
            .await
            .map_err(|_| CommitError::SessionCommitFailed)?;
        Ok(())
    }

    /// Writes one compaction result into this turn's session history.
    ///
    /// # Errors
    ///
    /// [`CommitError::SessionCommitFailed`] when the compaction could not be
    /// written, including when the clock reads before the epoch.
    pub async fn commit_context_compaction(
        &mut self,
        summary: CompactedSummaryHistoryTurn,
        active_prefix: Option<AssistantHistoryTurn>,
        retained_from: Option<ContextHistoryCut>,
    ) -> Result<(), CommitError> {
        let timestamp =
            UnixMillis::from_system_time(self.session.host.clock.now()).ok_or(CommitError::SessionCommitFailed)?;
        self.loaded
            .commit_context_compaction(
                summary,
                active_prefix,
                retained_from,
                timestamp.as_millis(),
                &self.tracer,
            )
            .await
            .map_err(|_| CommitError::SessionCommitFailed)?;
        Ok(())
    }
}

/// Resolves a child's live authority from the two pieces
/// [`TurnContext::resolve_live_authority`] and
/// [`crate::subagent_adapter::live::ChildLiveView::resolve`] both read: the
/// resolver installed on the turn, and the child the turn runs as.
///
/// Free-standing so a caller that has copied these two values out of a
/// [`TurnContext`], rather than holding the turn itself, resolves through
/// the same body, instead of a second copy that could drift from this one.
///
/// # Errors
///
/// [`ResolveError::HostAuthorityUnavailable`] when no resolver was installed,
/// [`ResolveError::ChildNotAttached`] when there is no child, and otherwise
/// whatever the walk itself ran into.
pub(crate) async fn resolve_live_authority(
    resolver: Option<&dyn AuthorityResolver>,
    child_id: Option<&SessionId>,
) -> Result<Snapshot, ResolveError> {
    let resolver = resolver.ok_or(ResolveError::HostAuthorityUnavailable)?;
    let child_id = child_id.ok_or(ResolveError::ChildNotAttached)?;
    resolver.resolve(child_id).await
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod constants;

/// A real session with a turn open over it, for tests in other modules.
///
/// [`TurnContext`] borrows its session and its write options for as long as it
/// lives, so nothing can own one and hand it out: a fixture that returned a
/// `TurnContext` would be returning a borrow of its own field. The turn is
/// therefore built inside [`RunningTurn::with_turn`] and lent to a closure,
/// which is the same arrangement production has, where the turn lives for one
/// call of the thing that opened the session.
///
/// The store and the home are held rather than dropped for the reason
/// [`super::turn_context::permission::approval_fixture::BlockedChild`] holds
/// its root: the session was opened against them, and a test that outlived them
/// would be exercising a session whose backing is gone.
#[cfg(test)]
pub(crate) mod turn_fixture;

/// That [`turn_fixture::RunningTurn`] hands back a turn that really writes.
///
/// The fixture is used from another module, so nothing there would notice if
/// it started handing out a turn whose writes went nowhere, or one whose
/// authority nobody installed. A test built on either would pass with the arm
/// under test deleted.
#[cfg(test)]
mod turn_fixture_tests;
