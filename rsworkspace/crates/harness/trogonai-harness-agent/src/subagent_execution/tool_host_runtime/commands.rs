//! The command-execution family: what running one command on [`Runtime`]
//! actually comes out to.
//!
//! `executeAuthorizedCommand` dispatches every command that does not need a
//! live child supervisor. Both of its stubbed arms are written now, through
//! `owner::durable::ControlAccess`, `pub use`d from `owner.rs`: an admitted
//! `.lifecycle.close` routes straight through `Owner::close`, which commits
//! the durable close and finishes the live half (join, slot shutdown,
//! stopped notifications) in the one call; an admitted `.lifecycle.cancel`'s
//! receipt side effect finishes the live half of a cancellation already
//! committed by `manager.execute` above it, through `Owner::\
//! complete_committed_cancellation`.

use std::time::Duration;

use trogonai_harness_mcp::access_policy::authority_generation;
use trogonai_harness_subagent::admission::{AdmissionError, AdmissionInput, AdmissionSnapshot};
use trogonai_harness_subagent::approval_registry::{RegistryError, RelationshipRegistration};
use trogonai_harness_subagent::authority::{ResolveError, Snapshot};
use trogonai_harness_subagent::child_worktree::WorktreeReport;
use trogonai_harness_subagent::command::{
    Command, LifecycleCommand, MessageCommand, RelationshipAction, RelationshipCommand,
};
use trogonai_harness_subagent::communication::{DeliveryContent, RelationshipApproval};
use trogonai_harness_subagent::create_store::{IdentityFinalization, IdentityResolution};
use trogonai_harness_subagent::execution::capture::CaptureRequest;
use trogonai_harness_subagent::execution::services::{ControlError, ServiceError};
use trogonai_harness_subagent::execution::waiter::ChildWaiter;
use trogonai_harness_subagent::lifecycle::LifecycleAction;
use trogonai_harness_subagent::manager::failure::{Failure, FailureCode};
use trogonai_harness_subagent::manager::{
    AdmittedIdentity, Context, Execution, RelationshipAuthorization, TargetAuthorization,
};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::operation::{OperationIdentitySource, ReceiptIdentity};
use trogonai_harness_subagent::text::RootUserEvidence;
use trogonai_harness_subagent::tool_host::options::{Defaults, ExecuteOptions, HumanCommandOptions};
use trogonai_harness_subagent::tool_host::status_publisher::ProgressSink;
use trogonai_harness_subagent::tool_host::{
    apply_create_defaults, bounded_failure, build_human_queued_root_user_context, command_target,
    encode_relationship_approval_intent, encode_result, encode_result_with_worktree, human_queued_root_user_message,
    isolation_refusal, normalize_retired_result, operation_identity_resolution, relationship_approval_label,
};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::SubagentStatus;
use trogonai_harness_types::operation::BoundOperationId;
use trogonai_harness_workspace::worktree::WorktreePlan;

use crate::subagent_execution::owner::{CloseError, ControlAccess, Owner, ResumeAccess};

use super::runtime::Runtime;

/// What a model-issued command came to, before it is written down.
pub(super) enum ModelAnswer {
    /// Already an envelope: a refusal, an inspection or an approval intent.
    Encoded(String),
    /// A settled result, written down once whatever drives the command's
    /// children has finished with them.
    Result {
        /// The identity the command ran under.
        operation_id: OperationId,
        /// What the manager settled on.
        result: Result<Execution, Failure>,
        /// The most the envelope may hold.
        max_result_bytes: usize,
    },
}

impl ModelAnswer {
    /// Writes the answer down, with what became of its child's worktree when
    /// the command settled one.
    pub(super) fn encode(self, worktree: Option<WorktreeReport>) -> String {
        match self {
            Self::Encoded(encoded) => encoded,
            Self::Result {
                operation_id,
                result,
                max_result_bytes,
            } => encode_result_with_worktree(&operation_id, &result, max_result_bytes, false, worktree.as_ref()),
        }
    }
}

/// Folding them here rather than at each caller keeps that answer identical while leaving this
/// file one channel to read instead of several.
const fn escaped_as_store_failure() -> Failure {
    Failure {
        code: FailureCode::StoreFailure,
        retryable: true,
    }
}

/// The name an operation issued for this invocation and epoch is filed
/// under.
///
/// Duplicates `messaging::issued_operation_id`, which is private to that
/// file: both are two lines around the same `BoundOperationId`, and neither
/// file is the other's to reach into for it.
#[expect(
    clippy::expect_used,
    reason = "an operation id trogonai issued itself is an admissible operation id"
)]
fn issued_operation_id(invocation_id: &str, source: OperationIdentitySource, epoch: u64) -> OperationId {
    let issued = BoundOperationId::issued(invocation_id, source.into(), epoch).to_string();
    OperationId::new(issued).expect("an operation id trogonai issued itself")
}

/// The epoch an operation was issued under and whether that issuance is
/// already admitted.
struct IdentityAdmission {
    epoch: u64,
    admitted: bool,
}

pub(super) use crate::subagent_execution::tool_host_runtime::constants::INSPECT_WAIT_EXTERNAL_POLL_MS;

/// What running one model-issued command settled into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelCommandOutcome {
    /// The manager ran the command, for whatever it came out to.
    Result(Result<Execution, Failure>),
    /// A relationship change is waiting on somebody to approve it.
    RelationshipApproval(RelationshipCommand),
    /// An adapter refused the command on its own terms, outside the manager.
    AdapterFailure {
        /// The child the refusal was about, where it was about one.
        child_id: Option<SessionId>,
        /// Why.
        code: &'static str,
        /// Whether asking again could answer differently.
        retryable: bool,
    },
}

fn publish_subagent_progress(defaults: &Defaults, progress: Option<&dyn ProgressSink>) {
    let Some(progress) = progress else {
        return;
    };
    progress.publish(&SubagentStatus {
        session_title: None,
        model: defaults.model.as_str().to_owned(),
        effort: defaults.effort.clone(),
        input_tokens: 0,
        context_window: None,
    });
}

impl Runtime<'_> {
    /// Lets go of the identity a model command was reserved under, once its
    /// outcome says there is nothing left to replay.
    pub async fn finish_model_outcome(
        &self,
        operation_id: &OperationId,
        outcome: ModelCommandOutcome,
    ) -> ModelCommandOutcome {
        let resolution = match &outcome {
            ModelCommandOutcome::Result(result) => operation_identity_resolution(result),
            ModelCommandOutcome::RelationshipApproval(_) => IdentityResolution::PendingApproval,
            ModelCommandOutcome::AdapterFailure { retryable, .. } => {
                if *retryable {
                    IdentityResolution::RetryableFailure
                } else {
                    IdentityResolution::StableFailure
                }
            }
        };
        if resolution.finalization() == IdentityFinalization::Retain {
            return outcome;
        }
        match self
            .finalize_operation_identity(operation_id, IdentityFinalization::Retire)
            .await
        {
            Ok(()) => outcome,
            Err(_) => ModelCommandOutcome::Result(Err(Failure::execute(FailureCode::ControlCommitIndeterminate))),
        }
    }

    /// Resolves what one child's next turn may do, as an owned, validated
    /// snapshot.
    ///
    /// # Errors
    ///
    /// [`ServiceError::AdmissionFailed`] when `request.child_id`'s authority
    /// cannot be resolved, or when what was resolved does not validate as an
    /// admission.
    pub async fn capture_admission(&self, request: &CaptureRequest) -> Result<AdmissionSnapshot, ServiceError> {
        Self::capture_admission_with(&self.authority_resolver, request).await
    }

    /// [`Self::capture_admission`], reached through a borrowed resolver
    /// rather than `&self`.
    ///
    /// Split out for the managed driver's services adapter, which carries the
    /// resolver but not the runtime.
    pub(crate) async fn capture_admission_with(
        authority_resolver: &super::runtime::RuntimeResolver<'_>,
        request: &CaptureRequest,
    ) -> Result<AdmissionSnapshot, ServiceError> {
        let snapshot = authority_resolver
            .resolve(&request.child_id)
            .await
            .map_err(|_: ResolveError| ServiceError::AdmissionFailed)?;
        AdmissionSnapshot::captured(admission_input(request, &snapshot))
            .map_err(|_: AdmissionError| ServiceError::AdmissionFailed)
    }

    /// Runs one already-admitted command, and follows through on what its
    /// receipt asks for.
    ///
    /// This does too, since the two switches decide different things at different times:
    /// routing needs only the command, and the follow-through needs the receipt the routing
    /// produced.
    ///
    /// # Errors
    ///
    /// [`Failure`] as whichever collaborator ran the command reported it.
    pub(super) async fn execute_authorized_command(
        &self,
        owner: &mut Owner<'_>,
        access: &ResumeAccess<'_>,
        command: Command,
        mut context: Context,
        defaults: &trogonai_harness_subagent::tool_host::options::Defaults,
    ) -> Result<Execution, Failure> {
        let identity_admitted = context
            .operation_identity
            .as_ref()
            .is_some_and(|identity| identity.admitted);
        if identity_admitted && matches!(command, Command::Configure(_) | Command::Lifecycle(_)) {
            context.target_authorization = TargetAuthorization::AttachedToRoot(self.root_id.clone());
        }

        let result = match &command {
            Command::Create(create) => self.create_child(create.clone(), &mut context, defaults).await,
            Command::Lifecycle(LifecycleCommand {
                action: LifecycleAction::Close,
                id,
            }) => {
                if identity_admitted {
                    // `Owner::close` commits the durable close through
                    // `manager.execute` itself and, on success, finishes the
                    // live half in the same call: unlike `.lifecycle.cancel`
                    // below, there is no separate receipt follow-through arm
                    // for close, because `complete_committed_close` (join,
                    // slot shutdown, stopped notifications) needs the receipt
                    // it just produced, not the one this outer match still
                    // has to fall through to build.
                    let mut control_access = ControlAccess::with_registry(&self.approvals);
                    owner
                        .close(&mut control_access, access, self.host, id, &context)
                        .await
                        .map_err(map_close_error)
                } else {
                    self.manager.execute(self.host, &command, &context).await
                }
            }
            Command::Relationship(RelationshipCommand {
                action: RelationshipAction::Detach,
                id,
                ..
            }) => owner.detach(self.host, id, &context).await,
            _ => self.manager.execute(self.host, &command, &context).await,
        };

        let Ok(Execution::Receipt(receipt)) = &result else {
            return result;
        };
        match &command {
            Command::Create(create) if create.prompt.is_some() => {
                self.request_start(owner, &receipt.target_id, false);
            }
            Command::Message(trogonai_harness_subagent::command::MessageCommand::Send { .. }) => {
                self.request_start(owner, &receipt.target_id, false);
            }
            Command::Lifecycle(LifecycleCommand {
                action: LifecycleAction::Cancel,
                id,
            }) => {
                // The durable half already committed inside `manager.execute`
                // above, so this only finishes the live half: signals the
                // slot and waiters, then retires the approvals the cancelled
                // child leaves unanswered. `Owner::cancel` is not called here
                // because it would redo `cancel_durable`'s commit this
                // receipt already proves happened.
                //
                // Passing `ControlAccess::without_registry()` here instead would compile and
                // run, and silently skip retiring the approvals.
                let mut access = ControlAccess::with_registry(&self.approvals);
                owner
                    .complete_committed_cancellation(&mut access, self.host, id, context.timestamp_ms)
                    .await
                    .map_err(map_control_error)?;
            }
            Command::Lifecycle(LifecycleCommand {
                action: action @ (LifecycleAction::Resume | LifecycleAction::Reopen),
                id,
            }) => {
                if *action == LifecycleAction::Reopen {
                    self.restore_worktree(id).await;
                }
                self.request_start(owner, id, *action == LifecycleAction::Resume);
            }
            _ => {}
        }
        result
    }

    /// Runs one command a person or an automation asked for, and hands back
    /// what the manager settled on rather than an encoded envelope.
    ///
    /// An inspection is answered straight from the manager, under a root actor and no identity
    /// at all: a human inspection is never replayed, so it needs none.
    ///
    /// # Errors
    ///
    /// [`Failure`] as whichever guard, collaborator or the manager refused.
    pub async fn execute_human_command(
        &self,
        owner: &mut Owner<'_>,
        access: &ResumeAccess<'_>,
        command: &mut Command,
        options: HumanCommandOptions,
    ) -> Result<Execution, Failure> {
        if let Command::Inspect(inspect) = &*command {
            self.recover_if_needed(owner, access, options.timestamp_ms).await;
            let target_id = inspect.id.clone();
            if target_id != self.root_id && !self.is_attached(&self.root_id, &target_id).await {
                return Err(Failure::execute(FailureCode::ChildUnavailable));
            }
            let mut context = Context::new(self.root_id.clone(), options.timestamp_ms);
            context.target_authorization = TargetAuthorization::AttachedToRoot(self.root_id.clone());
            return self.manager.execute(self.host, command, &context).await;
        }

        let identity_epoch = match options.identity_epoch {
            Some(epoch) => epoch.get(),
            None => match self
                .issue_operation_identity(options.invocation_id.as_str(), OperationIdentitySource::Human)
                .await
            {
                Ok(epoch) => epoch,
                Err(_) => return Err(escaped_as_store_failure()),
            },
        };
        let operation_id = issued_operation_id(
            options.invocation_id.as_str(),
            OperationIdentitySource::Human,
            identity_epoch,
        );
        let identity_admitted = match self.operation_identity_outstanding(&operation_id).await {
            Ok(admitted) => admitted,
            Err(_) => return Err(escaped_as_store_failure()),
        };
        self.recover_if_needed(owner, access, options.timestamp_ms).await;

        let identity = IdentityAdmission {
            epoch: identity_epoch,
            admitted: identity_admitted,
        };
        let result = self
            .execute_human_mutation(owner, access, command, &options, &operation_id, identity)
            .await;
        // A closed child runs no more, so its worktree goes now if it changed
        // nothing; a reopen puts it back. A person's command is answered with
        // the execution, not an envelope, so what became of it is not kept.
        if identity_admitted
            && matches!(
                &*command,
                Command::Lifecycle(LifecycleCommand {
                    action: LifecycleAction::Close,
                    ..
                })
            )
            && let Ok(Execution::Receipt(receipt)) = &result
        {
            self.settle_worktree(&receipt.target_id).await;
        }
        let result = normalize_retired_result(identity_admitted, result);
        self.finish_operation_result(&operation_id, result).await
    }

    /// Settles what a human-issued command that is not an inspection comes
    /// out to.
    async fn execute_human_mutation(
        &self,
        owner: &mut Owner<'_>,
        access: &ResumeAccess<'_>,
        command: &mut Command,
        options: &HumanCommandOptions,
        operation_id: &OperationId,
        identity: IdentityAdmission,
    ) -> Result<Execution, Failure> {
        let IdentityAdmission {
            epoch: identity_epoch,
            admitted: identity_admitted,
        } = identity;
        let root_user_intent_context =
            build_human_queued_root_user_context(command).map_err(|_| escaped_as_store_failure())?;
        let root_user_message = human_queued_root_user_message(command).map(str::to_owned);

        if let Command::Message(MessageCommand::Send { .. }) = &*command {
            let mut context = Context::new(self.root_id.clone(), options.timestamp_ms);
            context.root_user_intent_context = root_user_intent_context;
            context.root_user_evidence = root_user_message.and_then(|message| RootUserEvidence::new(vec![message]));
            context.operation_id = Some(operation_id.clone());
            context.operation_identity = Some(AdmittedIdentity {
                identity: ReceiptIdentity {
                    source: OperationIdentitySource::Human,
                    epoch: identity_epoch,
                },
                admitted: identity_admitted,
            });
            return self.send_message_with_operation(owner, command, context).await;
        }

        if let Some(target_id) = command_target(command) {
            let target_id = target_id.clone();
            let relationship_external = matches!(&*command, Command::Relationship(_));
            if identity_admitted
                && !relationship_external
                && target_id != self.root_id
                && !self.is_attached(&self.root_id, &target_id).await
            {
                return Err(Failure::execute(FailureCode::ChildUnavailable));
            }
        }

        if let Command::Create(create) = command {
            apply_create_defaults(create, &options.defaults);
        }

        let mut context = Context::new(self.root_id.clone(), options.timestamp_ms);
        context.root_user_intent_context = root_user_intent_context;
        context.root_user_evidence = root_user_message.and_then(|message| RootUserEvidence::new(vec![message]));
        context.operation_id = Some(operation_id.clone());
        context.operation_identity = Some(AdmittedIdentity {
            identity: ReceiptIdentity {
                source: OperationIdentitySource::Human,
                epoch: identity_epoch,
            },
            admitted: identity_admitted,
        });
        context.expected_generation = options.expected_generation;
        if let Command::Relationship(relationship) = &*command
            && relationship.action != RelationshipAction::Detach
        {
            context.relationship_authorization = RelationshipAuthorization::Direct;
        }

        let result = self
            .execute_authorized_command(owner, access, command.clone(), context, &options.defaults)
            .await;
        // A human's answer carries the code alone; the reason is not kept past it.
        drop(self.take_isolation_refusal(operation_id));
        result
    }

    /// Runs one command the model asked for, and answers with the encoded
    /// envelope a tool call gets back.
    ///
    /// An inspection never touches identity or admission, so it is routed straight to
    /// `Runtime::execute_model_inspection`; everything else is admitted for permission
    /// escalation before an identity is ever issued for it, which is what lets the refusal
    /// below name the raw invocation id rather than a bound operation id nothing was issued
    /// for.
    ///
    /// Folded into a `store_failure` refusal here instead, for the same reason as
    /// `escaped_as_store_failure`, since this function answers with an encoded envelope rather
    /// than a `Result`.
    ///
    /// Production goes through [`Runtime::execute_owned`], which drives the
    /// children in between; this undriven form is what a test pins.
    #[cfg(test)]
    pub(crate) async fn execute(
        &self,
        owner: &mut Owner<'_>,
        access: &ResumeAccess<'_>,
        command: &mut Command,
        options: ExecuteOptions<'_>,
    ) -> String {
        let answer = self.answer(owner, access, command, options).await;
        answer.encode(None)
    }

    /// [`Runtime::execute`], stopping short of writing a settled result down,
    /// so a caller that drives the children the command started can report
    /// what their worktrees came to in the same answer.
    pub(super) async fn answer(
        &self,
        owner: &mut Owner<'_>,
        access: &ResumeAccess<'_>,
        command: &mut Command,
        options: ExecuteOptions<'_>,
    ) -> ModelAnswer {
        if matches!(&*command, Command::Inspect(_)) {
            return ModelAnswer::Encoded(self.execute_model_inspection(owner, access, command, &options).await);
        }

        #[expect(
            clippy::expect_used,
            reason = "a tool call id trogonai already validated is an admissible operation id"
        )]
        let raw_operation_id = OperationId::new(options.invocation_id.as_str())
            .expect("a tool call id trogonai already validated is an admissible operation id");
        // Read before an identity is issued or a reservation saved: a child
        // that asked for a worktree it cannot have is refused with the reason,
        // never started in the parent's checkout, and leaves nothing behind.
        // The create then makes the worktree from this plan rather than
        // reading the repository again.
        let worktree_plan = match &*command {
            Command::Create(create) => match self.worktrees.plan_for(create.configuration.isolation).await {
                Ok(plan) => plan,
                Err(why) => {
                    return ModelAnswer::Encoded(isolation_refusal(&raw_operation_id, &why, options.max_result_bytes));
                }
            },
            _ => None,
        };
        match self
            .admit_model_command(command, &options.caller_id, options.parent_permission_mode)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                return ModelAnswer::Encoded(bounded_failure(
                    &raw_operation_id,
                    command_target(command),
                    "permission_escalation",
                    false,
                    options.max_result_bytes,
                ));
            }
            Err(_) => {
                return ModelAnswer::Encoded(bounded_failure(
                    &raw_operation_id,
                    command_target(command),
                    "store_failure",
                    true,
                    options.max_result_bytes,
                ));
            }
        }

        let identity_epoch = match options.identity_epoch {
            Some(epoch) => epoch.get(),
            None => match self
                .issue_operation_identity(options.invocation_id.as_str(), OperationIdentitySource::Model)
                .await
            {
                Ok(epoch) => epoch,
                Err(_) => {
                    return ModelAnswer::Encoded(bounded_failure(
                        &raw_operation_id,
                        command_target(command),
                        "store_failure",
                        true,
                        options.max_result_bytes,
                    ));
                }
            },
        };
        let operation_id = issued_operation_id(
            options.invocation_id.as_str(),
            OperationIdentitySource::Model,
            identity_epoch,
        );
        let identity_admitted = match self.operation_identity_outstanding(&operation_id).await {
            Ok(admitted) => admitted,
            Err(_) => {
                return ModelAnswer::Encoded(bounded_failure(
                    &operation_id,
                    command_target(command),
                    "store_failure",
                    true,
                    options.max_result_bytes,
                ));
            }
        };
        self.recover_if_needed(owner, access, options.timestamp_ms).await;

        let identity = IdentityAdmission {
            epoch: identity_epoch,
            admitted: identity_admitted,
        };
        let outcome = self
            .execute_model_mutation(owner, access, command, &options, &operation_id, identity, worktree_plan)
            .await;
        let outcome = self.finish_model_outcome(&operation_id, outcome).await;
        // The worktree was refused after the plan was read, so the reason
        // is told the same way a refused plan's is.
        if let Some(why) = self.take_isolation_refusal(&operation_id)
            && let ModelCommandOutcome::Result(Err(failure)) = &outcome
            && failure.code == FailureCode::IsolationUnavailable
        {
            return ModelAnswer::Encoded(isolation_refusal(&operation_id, &why, options.max_result_bytes));
        }
        match outcome {
            ModelCommandOutcome::Result(result) => ModelAnswer::Result {
                operation_id,
                result,
                max_result_bytes: options.max_result_bytes,
            },
            ModelCommandOutcome::RelationshipApproval(relationship) => ModelAnswer::Encoded(
                encode_relationship_approval_intent(&operation_id, &relationship, options.max_result_bytes),
            ),
            ModelCommandOutcome::AdapterFailure {
                child_id,
                code,
                retryable,
            } => ModelAnswer::Encoded(bounded_failure(
                &operation_id,
                child_id.as_ref(),
                code,
                retryable,
                options.max_result_bytes,
            )),
        }
    }

    /// Settles what a model-issued command that is not an inspection comes
    /// out to.
    ///
    /// A non-detach relationship with no approval already in hand registers one and answers
    /// [`ModelCommandOutcome::RelationshipApproval`] instead of running the command at all;
    /// everything else runs through [`Runtime::execute_authorized_command`].
    #[expect(
        clippy::too_many_arguments,
        reason = "the worktree plan is read before the identity is issued, so it arrives apart from it"
    )]
    async fn execute_model_mutation(
        &self,
        owner: &mut Owner<'_>,
        access: &ResumeAccess<'_>,
        command: &mut Command,
        options: &ExecuteOptions<'_>,
        operation_id: &OperationId,
        identity: IdentityAdmission,
        worktree_plan: Option<WorktreePlan>,
    ) -> ModelCommandOutcome {
        let IdentityAdmission {
            epoch: identity_epoch,
            admitted: identity_admitted,
        } = identity;
        if let Command::Message(MessageCommand::Send { .. }) = &*command {
            let mut context = Context::new(options.caller_id.clone(), options.timestamp_ms);
            context.root_user_intent_context = options.root_user_intent_context.clone();
            context.root_user_evidence = options.root_user_evidence.clone();
            context.operation_id = Some(operation_id.clone());
            context.operation_identity = Some(AdmittedIdentity {
                identity: ReceiptIdentity {
                    source: OperationIdentitySource::Model,
                    epoch: identity_epoch,
                },
                admitted: identity_admitted,
            });
            let result = self.send_message_with_operation(owner, command, context).await;
            let result = normalize_retired_result(identity_admitted, result);
            return ModelCommandOutcome::Result(result);
        }

        if identity_admitted
            && options.caller_id != self.root_id
            && !self.is_attached(&self.root_id, &options.caller_id).await
        {
            return ModelCommandOutcome::Result(Err(Failure::execute(FailureCode::CallerUnavailable)));
        }

        if let Some(target_id) = command_target(command) {
            let target_id = target_id.clone();
            let relationship_external = matches!(
                &*command,
                Command::Relationship(RelationshipCommand { action, .. })
                    if *action != RelationshipAction::Detach
            );
            if identity_admitted
                && !relationship_external
                && target_id != options.caller_id
                && !self.is_attached(&options.caller_id, &target_id).await
            {
                return ModelCommandOutcome::Result(Err(Failure::execute(FailureCode::ChildUnavailable)));
            }
        }

        match self
            .admit_model_command(command, &options.caller_id, options.parent_permission_mode)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                return ModelCommandOutcome::AdapterFailure {
                    child_id: command_target(command).cloned(),
                    code: "permission_escalation",
                    retryable: false,
                };
            }
            Err(_) => {
                return ModelCommandOutcome::AdapterFailure {
                    child_id: command_target(command).cloned(),
                    code: "store_failure",
                    retryable: true,
                };
            }
        }

        if let Command::Create(create) = command {
            apply_create_defaults(create, &options.defaults);
        }

        let mut context = Context::new(options.caller_id.clone(), options.timestamp_ms);
        context.root_user_intent_context = options.root_user_intent_context.clone();
        context.root_user_evidence = options.root_user_evidence.clone();
        context.operation_id = Some(operation_id.clone());
        context.operation_identity = Some(AdmittedIdentity {
            identity: ReceiptIdentity {
                source: OperationIdentitySource::Model,
                epoch: identity_epoch,
            },
            admitted: identity_admitted,
        });
        context.worktree_plan = worktree_plan;

        if let Command::Relationship(relationship) = &*command {
            let relationship = relationship.clone();
            let approval_id = match (relationship.action, options.relationship_approval_id.clone()) {
                (RelationshipAction::Detach, _) => None,
                (_, Some(approval_id)) => Some(approval_id),
                (action, None) => {
                    // Every action but detach waits on somebody, so it names an approval and a label;
                    // one that names neither is refused rather than run unapproved.
                    let (Some(label), Some(approval)) = (
                        relationship_approval_label(action),
                        RelationshipApproval::new(
                            action,
                            relationship
                                .parent_id
                                .clone()
                                .unwrap_or_else(|| options.caller_id.clone()),
                            operation_id.clone(),
                        ),
                    ) else {
                        return ModelCommandOutcome::AdapterFailure {
                            child_id: Some(relationship.id),
                            code: "approval_registration_failed",
                            retryable: false,
                        };
                    };
                    if !identity_admitted {
                        return ModelCommandOutcome::Result(Err(Failure::execute(FailureCode::OperationReplayExpired)));
                    }
                    #[expect(
                        clippy::expect_used,
                        reason = "the approval labels this crate wrote are short and hold no NUL"
                    )]
                    let label = DeliveryContent::new(label).expect("a label this crate wrote is bounded");
                    let registration = RelationshipRegistration {
                        stable_request_id: operation_id.clone(),
                        child_id: relationship.id.clone(),
                        root_id: self.root_id.clone(),
                        relationship: approval,
                        label,
                        operation_identity_admitted: identity_admitted,
                        timestamp_ms: options.timestamp_ms,
                    };
                    return match self
                        .approvals
                        .register_relationship(self.host.tracer, registration)
                        .await
                    {
                        Ok(()) => ModelCommandOutcome::RelationshipApproval(relationship),
                        Err(RegistryError::CapacityExceeded) => ModelCommandOutcome::AdapterFailure {
                            child_id: Some(relationship.id),
                            code: "communication_capacity_exceeded",
                            retryable: false,
                        },
                        Err(_) => ModelCommandOutcome::AdapterFailure {
                            child_id: Some(relationship.id),
                            code: "approval_registration_failed",
                            retryable: false,
                        },
                    };
                }
            };
            context.relationship_authorization =
                approval_id.map_or(RelationshipAuthorization::None, RelationshipAuthorization::Approval);
        }

        let result = self
            .execute_authorized_command(owner, access, command.clone(), context, &options.defaults)
            .await;
        let result = normalize_retired_result(identity_admitted, result);
        ModelCommandOutcome::Result(result)
    }

    /// Answers one model-issued inspection, waiting for a change if the
    /// command asked to.
    ///
    /// An inspection needs no identity: it is answered fresh every call, under a bound
    /// operation id at a fixed epoch of zero, since it is never replayed. Each pass registers a
    /// fresh waiter for the target before checking the tree, runs the inspection, and, if a
    /// wait was asked for and is not yet satisfied, sleeps on that same waiter for whichever is
    /// shorter of the time left before the deadline and the external poll interval, before
    /// trying again.
    async fn execute_model_inspection(
        &self,
        owner: &mut Owner<'_>,
        access: &ResumeAccess<'_>,
        command: &Command,
        options: &ExecuteOptions<'_>,
    ) -> String {
        let Command::Inspect(inspect) = command else {
            unreachable!("the only caller that reaches this checked the command is an inspection first")
        };
        let operation_id = issued_operation_id(options.invocation_id.as_str(), OperationIdentitySource::Model, 0);
        self.recover_if_needed(owner, access, options.timestamp_ms).await;
        let target_id = inspect.id.clone();
        let wait = inspect.wait.map(|requested| {
            (
                requested,
                self.host.clock.elapsed() + Duration::from_millis(requested.timeout_ms),
            )
        });

        loop {
            let waiter = ChildWaiter::for_child(target_id.clone());
            if wait.is_some() && owner.register_child_waiter(&waiter).is_err() {
                return bounded_failure(&operation_id, None, "store_failure", true, options.max_result_bytes);
            }

            let mut answer = None;
            if options.caller_id != self.root_id && !self.is_attached(&self.root_id, &options.caller_id).await {
                answer = Some(bounded_failure(
                    &operation_id,
                    None,
                    "caller_unavailable",
                    false,
                    options.max_result_bytes,
                ));
            } else if target_id != options.caller_id && !self.is_attached(&options.caller_id, &target_id).await {
                answer = Some(bounded_failure(
                    &operation_id,
                    Some(&target_id),
                    "child_unavailable",
                    false,
                    options.max_result_bytes,
                ));
            } else {
                let mut context = Context::new(options.caller_id.clone(), options.timestamp_ms);
                context.target_authorization = TargetAuthorization::AttachedToRoot(self.root_id.clone());
                let result = self.manager.execute(self.host, command, &context).await;

                match (wait, &result) {
                    (None, _) | (Some(_), Err(_)) => {
                        answer = Some(encode_result(&operation_id, &result, options.max_result_bytes, false));
                    }
                    (Some(_), Ok(Execution::Receipt(_))) => {
                        unreachable!("an inspection command never answers with a receipt")
                    }
                    (Some((requested_wait, deadline)), Ok(Execution::Inspection(inspection))) => {
                        #[expect(
                            clippy::expect_used,
                            reason = "an inspection the manager just ran names a settled status"
                        )]
                        let status = inspection
                            .status
                            .expect("an inspection the manager just ran names a settled status");
                        if requested_wait.satisfied_by(inspection.generation, status) {
                            publish_subagent_progress(&options.defaults, options.progress);
                            answer = Some(encode_result(&operation_id, &result, options.max_result_bytes, false));
                        } else {
                            let now = self.host.clock.elapsed();
                            let remaining = deadline.saturating_sub(now);
                            if remaining.is_zero() {
                                publish_subagent_progress(&options.defaults, options.progress);
                                answer = Some(encode_result(&operation_id, &result, options.max_result_bytes, true));
                            } else {
                                publish_subagent_progress(&options.defaults, options.progress);
                                let poll = remaining.min(Duration::from_millis(INSPECT_WAIT_EXTERNAL_POLL_MS as u64));
                                waiter.wait(self.host.timer, poll).await;
                            }
                        }
                    }
                }
            }

            if wait.is_some() {
                owner.unregister_child_waiter(&waiter);
            }
            if let Some(answer) = answer {
                return answer;
            }
        }
    }
}

/// Translates a refusal to finish a committed cancellation or close into the
/// seam's own error.
///
/// `complete_committed_cancellation` and `complete_committed_close` both
/// produce only `ControlStoreFailed` today, from the registry failing to
/// invalidate the child's approvals or `Owner::join` finding another caller
/// already joining it; the other arms are handled for whichever collaborator
/// this grows to call next, mapped to their nearest existing [`FailureCode`]
/// rather than a new one invented for a path nothing here can reach yet.
fn map_control_error(error: ControlError) -> Failure {
    Failure::execute(match error {
        ControlError::ChildNotFound => FailureCode::ControlNotFound,
        ControlError::ControlLockBusy => FailureCode::ControlLockBusy,
        ControlError::ControlLockUnsupported => FailureCode::ControlLockUnsupported,
        ControlError::ControlStoreFailed | ControlError::ExternalBusy => FailureCode::StoreFailure,
    })
}

/// Translates a refusal to close a child into the seam's own error.
///
/// `Owner::close` either refuses outright, before anything commits, or
/// commits and then fails to finish the live half; the first is already a
/// [`Failure`] the manager itself produced, so it is unwrapped rather than
/// remapped, and the second reuses [`map_control_error`].
fn map_close_error(error: CloseError) -> Failure {
    match error {
        CloseError::Refused(failure) => failure,
        CloseError::Control(control_error) => map_control_error(control_error),
    }
}

/// What one child's turn is admitted to run with, read off a live snapshot.
fn admission_input(request: &CaptureRequest, snapshot: &Snapshot) -> AdmissionInput {
    let view = snapshot.view();
    let mut input = AdmissionInput::new(
        request.parent_id.as_str(),
        request.source_id.as_str(),
        request.preferences.model.as_str(),
    );
    input.effort = request.preferences.effort.clone();
    input.permission_mode = view.permission_mode;
    input.tool_names = view.tools.iter().map(|name| name.as_str().to_owned()).collect();
    input.rules = view.rules.clone();
    input.grants = view.grants.grants().to_vec();
    input.permission_state = snapshot.permission_state().clone();
    input.integration_names = view.integrations.iter().map(|name| name.as_str().to_owned()).collect();
    input.authority_generation = snapshot
        .mcp_view()
        .map(|view| authority_generation(view).get())
        .unwrap_or(0);
    input.mcp_view = snapshot.mcp_view().cloned();
    input
}

#[cfg(test)]
mod tests;
