//! The seam between the subagent tool and whatever actually runs a child turn.
//!
//! The `Runtime` that installs this seam also supervises live children
//! through it: [`runtime::Runtime::owner_value`] builds the
//! `execution::Owner` a caller drives a child with, and
//! [`runtime::Runtime`] itself implements this module's [`ChildRunner`] and
//! [`crate::subagent_execution::services::Services`] so that owner has
//! something to call back into.

use async_trait::async_trait;
use trogonai_harness_host::CancelToken;

use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_subagent::{AdmissionSnapshot, QueuedMessage};

use crate::subagent_execution::turn_context::TurnContext;

pub mod commands;
mod constants;
#[cfg(test)]
pub mod harness;
pub mod identity;
pub mod lifecycle;
#[cfg(test)]
mod live_authority_tests;
pub mod managed;
pub mod messaging;
pub mod notification;
pub mod owner_view;
pub mod permission;
pub mod recovery;
pub mod running;
pub mod runtime;
pub mod worktrees;

/// Whatever actually runs one child's turn.
///
/// The context is the implementor: a host builds a runner over the calling context and passes
/// it to the runtime for each call.
///
/// The two signatures have to agree or the forward cannot be written.
#[async_trait(?Send)]
pub trait ChildRunner {
    /// Runs `message` as a turn on `turn`, under the authority `admission`
    /// settled, stopping early if `cancel` is raised.
    ///
    /// `communication` is the caller's hold on the child's communication
    /// branch, the same one [`TurnContext::tool_activity_recorder`] needs to
    /// build a recorder. It is loaned rather than owned: an implementor that
    /// wants a recorder for this turn takes it out with
    /// [`Option::take`], and must put it back with `communication.replace(..)`
    /// before returning, win or lose, so the caller can keep using its own
    /// hold once the turn is over. An implementor with no use for it may
    /// simply leave it untouched.
    ///
    /// # Errors
    ///
    /// Returns [`ServiceError`] when the turn could not be admitted, the
    /// provider failed it, or it was cancelled before it finished.
    ///
    /// [`TurnContext::tool_activity_recorder`]:
    ///     crate::subagent_execution::turn_context::TurnContext::tool_activity_recorder
    async fn run(
        &self,
        turn: &mut TurnContext<'_>,
        message: QueuedMessage,
        admission: AdmissionSnapshot,
        cancel: &CancelToken,
        communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError>;

    /// Hears that a delegation was settled without running the child, or that
    /// a message to a running child was delivered. A runner with no one to
    /// tell may ignore it.
    fn note_delegation(&self, _delegation: DelegationNote<'_>) {}
}

/// What happened to a delegation without the child being run for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelegationStep {
    /// The answer to a call the child already finished was given again.
    Replayed,
    /// A message for the running child is waiting to be applied.
    FeedbackQueued,
    /// The running child applied a message.
    FeedbackApplied,
    /// The running child could not apply a message.
    FeedbackNotApplied,
}

/// A delegation step, with the child and work it concerns.
#[derive(Debug, Clone, Copy)]
pub struct DelegationNote<'a> {
    /// The child session.
    pub child_id: &'a trogonai_harness_types::SessionId,
    /// The durable work.
    pub work_id: &'a str,
    /// The operation the call was issued as.
    pub operation_id: &'a str,
    /// What happened.
    pub step: DelegationStep,
}

/// A runner that refuses every turn.
///
/// The runtime takes its runner per call, so nothing installs this one. It stands in where a
/// call path cannot start a child, and reports rather than panics if one is started anyway.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableChildRunner;

#[async_trait(?Send)]
impl ChildRunner for UnavailableChildRunner {
    async fn run(
        &self,
        _turn: &mut TurnContext<'_>,
        _message: QueuedMessage,
        _admission: AdmissionSnapshot,
        _cancel: &CancelToken,
        _communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        Err(ServiceError::ProviderFailed)
    }
}
