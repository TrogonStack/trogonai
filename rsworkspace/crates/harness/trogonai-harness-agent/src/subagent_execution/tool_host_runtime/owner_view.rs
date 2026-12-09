//! The owner a runtime supervises its children through, and the runner it
//! forwards their turns to.

use async_trait::async_trait;
use trogonai_harness_host::CancelToken;

use trogonai_harness_subagent::AdmissionSnapshot;
use trogonai_harness_subagent::QueuedMessage;
use trogonai_harness_subagent::execution::capture::CaptureRequest;
use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;

use crate::subagent_execution::owner::Owner;
use crate::subagent_execution::services::Services;
use crate::subagent_execution::tool_host_runtime::ChildRunner;
use crate::subagent_execution::tool_host_runtime::runtime::Runtime;
use crate::subagent_execution::turn_context::TurnContext;
use trogonai_harness_subagent::command::{Command, LifecycleCommand, MessageCommand};
use trogonai_harness_subagent::lifecycle::LifecycleAction;

impl<'call> Runtime<'call> {
    /// Executes a command and drives its ordinary children before releasing
    /// the per-call owner.
    ///
    /// This is the only public way to run a command: executing without the
    /// drive leaves a persistent child queued for good and skips the running
    /// cap, so the undriven `Runtime::execute` stays inside this crate. The
    /// returned envelope acknowledges the command; child success or failure
    /// remains in the canonical control record and history.
    pub async fn execute_owned(
        &self,
        runner: &dyn ChildRunner,
        access: &crate::subagent_execution::owner::ResumeAccess<'_>,
        command: &mut trogonai_harness_subagent::command::Command,
        options: trogonai_harness_subagent::tool_host::options::ExecuteOptions<'_>,
    ) -> String {
        // Held across the drive below: the child this command starts runs inside this call.
        let running = match self.admit_running_command(command) {
            Ok(running) => running,
            Err(target) => {
                #[expect(
                    clippy::expect_used,
                    reason = "a tool call id trogonai already validated is an admissible operation id"
                )]
                let operation_id = trogonai_harness_subagent::name::OperationId::new(options.invocation_id.as_str())
                    .expect("a tool call id trogonai already validated is an admissible operation id");
                return trogonai_harness_subagent::tool_host::limit_refusal(
                    &operation_id,
                    target.as_ref(),
                    trogonai_harness_subagent::child_limit::ChildLimit::RunningChildren,
                    options.max_result_bytes,
                );
            }
        };
        let services = self.services(runner);
        let mut owner = self.owner_value(&services);
        let answer = self.answer(&mut owner, access, command, options).await;
        owner.drive_started(access, self.host).await;
        drop(running);
        // Once the drive is over a one-off child has finished, and a closed
        // child never runs again, so its worktree is cleaned up here and the
        // answer says what became of it.
        let worktree = match &answer {
            super::commands::ModelAnswer::Result {
                result: Ok(trogonai_harness_subagent::manager::Execution::Receipt(receipt)),
                ..
            } => self.settle_worktree(&receipt.target_id).await,
            _ => None,
        };
        answer.encode(worktree)
    }

    /// Takes a place among the root's running children for a command that starts a turn.
    ///
    /// Answers `Ok(None)` for a command that starts none, including a message or resume for a
    /// child already running, which only adds to the turn under way. At the cap it answers
    /// `Err` with the child the refusal is about, when the command names one.
    fn admit_running_command(
        &self,
        command: &trogonai_harness_subagent::command::Command,
    ) -> Result<Option<super::running::RunningChildPermit<'_>>, Option<trogonai_harness_types::SessionId>> {
        let target = match command {
            Command::Create(create) if create.prompt.is_some() => None,
            Command::Message(MessageCommand::Send { id, .. })
            | Command::Lifecycle(LifecycleCommand {
                action: LifecycleAction::Resume | LifecycleAction::Reopen,
                id,
            }) => {
                if self.running.is_running(id) {
                    return Ok(None);
                }
                Some(id.clone())
            }
            _ => return Ok(None),
        };
        let permit = self.running.try_admit().ok_or_else(|| target.clone())?;
        if let Some(id) = target {
            permit.bind(id);
        }
        Ok(Some(permit))
    }

    /// An owner over this runtime's sessions, reaching back through it for the
    /// services a child's turn runs on and for the clock a child's work
    /// reports against.
    ///
    /// `alloc` is gone with the allocator. `notification_clock` is gone because
    /// `notificationNow` discarded its context and its whole body was one call to the platform
    /// clock, which is a handed-in seam rather than a function pointer. The live authority
    /// resolver is borrowed through [`Services`]; the approval registry remains owned by the
    /// runtime.
    ///
    /// The remaining difference is the one that matters. That is the per-call view: what is
    /// borrowed is rebuilt freely, what is owned is the caller's to hold.
    #[must_use]
    pub(crate) fn owner_value<'a>(&'a self, services: &'a RuntimeServices<'a, 'call>) -> Owner<'a> {
        Owner::with_persistence(std::rc::Rc::clone(&self.ordinary), &self.manager, services, Some(self))
    }

    /// The services one call's owner runs through: this runtime's admission
    /// and authority, and `runner` for that call's child turns.
    ///
    /// The runner is per call rather than stored on the runtime because it
    /// borrows the calling context, which the runtime outlives.
    #[must_use]
    pub(crate) const fn services<'a>(&'a self, runner: &'a dyn ChildRunner) -> RuntimeServices<'a, 'call> {
        RuntimeServices { runtime: self, runner }
    }
}

/// A runtime paired with the runner for one call; see [`Runtime::services`].
pub(crate) struct RuntimeServices<'a, 'call> {
    runtime: &'a Runtime<'call>,
    runner: &'a dyn ChildRunner,
}

/// A child's turn goes to the runner this call was given.
#[async_trait(?Send)]
impl ChildRunner for RuntimeServices<'_, '_> {
    async fn run(
        &self,
        turn: &mut TurnContext<'_>,
        message: QueuedMessage,
        admission: AdmissionSnapshot,
        cancel: &CancelToken,
        communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        self.runner.run(turn, message, admission, cancel, communication).await
    }

    fn note_delegation(&self, delegation: super::DelegationNote<'_>) {
        self.runner.note_delegation(delegation);
    }
}

/// The seam [`Runtime::owner_value`] installs, so that an owner asking for an
/// admission reaches the runtime that built it and a turn reaches the call's runner.
///
/// Both halves are the trait here, and the supertrait bound is what makes the pair inseparable:
/// an owner cannot be handed something that settles admissions but cannot run a turn.
#[async_trait(?Send)]
impl Services for RuntimeServices<'_, '_> {
    fn live_authority(&self) -> Option<&dyn trogonai_harness_subagent::authority::AuthorityResolver> {
        Some(&self.runtime.authority_resolver)
    }

    async fn capture(&self, request: CaptureRequest) -> Result<AdmissionSnapshot, ServiceError> {
        self.runtime.capture_admission(&request).await
    }
}

#[cfg(test)]
mod tests;
