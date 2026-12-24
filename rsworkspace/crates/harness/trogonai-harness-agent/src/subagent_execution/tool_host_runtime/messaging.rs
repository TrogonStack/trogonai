//! Putting a message on a child's queue, and waking the child to read it.
//!
//! The three are one family: a send is admitted under an operation identity,
//! checked against the tree, handed to the manager, and then, if it produced a
//! receipt, followed by a wake so the child reads what was just queued for it.
//! The wake is the only part that needs a live owner, and it is the last thing
//! that happens, which is why the family can be written before the owner is
//! wired into the host.

use trogonai_harness_host::trace_log;
use trogonai_harness_subagent::command::{Command, CommandInput, MessageCommand, MessageInput, MessageSendInput};
use trogonai_harness_subagent::manager::failure::{Failure, FailureCode};
use trogonai_harness_subagent::manager::{AdmittedIdentity, Context, Execution, TargetAuthorization};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::operation::{OperationIdentitySource, ReceiptIdentity};
use trogonai_harness_subagent::text::RootUserEvidence;
use trogonai_harness_subagent::tool_host::options::MessageSendOptions;
use trogonai_harness_subagent::tool_host::{build_human_queued_root_user_context, normalize_retired_result};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::operation::BoundOperationId;

use crate::subagent_execution::owner::{Owner, ResumeAccess};
use crate::subagent_execution::tool_host_runtime::runtime::{Runtime, trace_id};

use crate::subagent_execution::tool_host_runtime::constants::TRACE_SCOPE;

/// Folding them here rather than at the caller keeps that answer identical while leaving a
/// caller with one channel to read instead of two.
const fn escaped_as_store_failure() -> Failure {
    Failure {
        code: FailureCode::StoreFailure,
        retryable: true,
    }
}

impl Runtime<'_> {
    /// Puts a person's message on a child's queue, under a fresh identity or
    /// one the caller already holds.
    ///
    /// The identity comes first and is settled last: the epoch is issued before
    /// anything is written, and the record is told the operation is over once
    /// the manager has answered. A caller retrying under an epoch it already
    /// holds passes it in, and gets the first attempt's answer rather than a
    /// second message on the queue.
    ///
    /// Every one of them is a [`Failure`] here, for the reason on `escaped_as_store_failure`.
    ///
    /// # Errors
    ///
    /// [`Failure`] naming what the tree, the record or the manager refused.
    pub async fn send_message(
        &self,
        owner: &mut Owner<'_>,
        access: &ResumeAccess<'_>,
        options: MessageSendOptions,
    ) -> Result<Execution, Failure> {
        let command = Command::validated(CommandInput {
            message: Some(MessageInput {
                send: Some(MessageSendInput {
                    id: options.child_id.as_str().to_owned(),
                    content: options.content.clone(),
                }),
                milestone: None,
            }),
            ..CommandInput::default()
        })
        .map_err(|_| escaped_as_store_failure())?;

        let epoch = match options.identity_epoch {
            Some(held) => held.get(),
            None => self
                .issue_operation_identity(options.invocation_id.as_str(), OperationIdentitySource::Human)
                .await
                .map_err(|_| escaped_as_store_failure())?,
        };
        let operation_id = issued_operation_id(options.invocation_id.as_str(), OperationIdentitySource::Human, epoch);
        let admitted = self
            .operation_identity_outstanding(&operation_id)
            .await
            .map_err(|_| escaped_as_store_failure())?;

        self.recover_if_needed(owner, access, options.timestamp_ms).await;

        let mut context = Context::new(options.caller_id.clone(), options.timestamp_ms);
        context.root_user_intent_context =
            build_human_queued_root_user_context(&command).map_err(|_| escaped_as_store_failure())?;
        context.root_user_evidence = RootUserEvidence::new(vec![options.content]);
        context.operation_id = Some(operation_id.clone());
        context.operation_identity = Some(AdmittedIdentity {
            identity: ReceiptIdentity {
                source: OperationIdentitySource::Human,
                epoch,
            },
            admitted,
        });

        let result = self.send_message_with_operation(owner, &command, context).await;
        let result = normalize_retired_result(admitted, result);
        self.finish_operation_result(&operation_id, result).await
    }

    /// Hands one already-named send to the manager, and wakes the child it
    /// landed on.
    ///
    /// The two guards refuse a caller that cannot be reached from the root and
    /// a target that is neither the caller nor anything the caller is related
    /// to. Both are skipped for an identity the record no longer holds: a
    /// caller replaying an expired operation is told the identity expired, and
    /// that answer must not be pre-empted by a tree check that would report
    /// something else about a tree the caller is no longer being judged
    /// against.
    ///
    /// # Panics
    ///
    /// Both call sites check that before calling, so reaching any other arm is a programming
    /// error rather than a state to answer.
    ///
    /// # Errors
    ///
    /// [`Failure`] naming what the tree or the manager refused.
    pub(super) async fn send_message_with_operation(
        &self,
        owner: &mut Owner<'_>,
        command: &Command,
        context: Context,
    ) -> Result<Execution, Failure> {
        let Command::Message(MessageCommand::Send { id: target_id, .. }) = command else {
            unreachable!("a send is the only command this admits, and both callers check first")
        };
        let admitted = context
            .operation_identity
            .as_ref()
            .is_some_and(|identity| identity.admitted);
        let caller_id = context.actor_id.clone();

        if admitted && caller_id != self.root_id && !self.is_attached(&self.root_id, &caller_id).await {
            return Err(Failure::execute(FailureCode::CallerUnavailable));
        }
        if admitted && *target_id != caller_id {
            let directly_related = self.is_direct_parent(&caller_id, target_id).await
                || self.is_direct_parent(target_id, &caller_id).await;
            if !directly_related && !self.is_attached(&caller_id, target_id).await {
                return Err(Failure::execute(FailureCode::ChildUnavailable));
            }
        }

        let mut context = context;
        if admitted && caller_id == self.root_id && *target_id != caller_id {
            context.target_authorization = TargetAuthorization::AttachedToRoot(self.root_id.clone());
        }

        let result = self.manager.execute(self.host, command, &context).await;
        if let Ok(Execution::Receipt(receipt)) = &result {
            self.request_start(owner, &receipt.target_id, false);
        }
        result
    }

    /// Asks the owner to run a child, and carries on if it will not.
    ///
    /// A wake that fails leaves the message on the queue for whoever starts the child next, so
    /// the caller that queued it is told its send landed, which it did.
    pub(super) fn request_start(&self, owner: &mut Owner<'_>, child_id: &SessionId, retry_interrupted: bool) {
        if let Err(error) = owner.start(child_id, retry_interrupted) {
            trace_log!(
                self.host.tracer,
                TRACE_SCOPE,
                "child wake failed child_id={} outcome={}",
                trace_id(child_id.as_str()),
                error
            );
        }
    }
}

/// The name an operation issued for this invocation and epoch is filed under.
#[expect(
    clippy::expect_used,
    reason = "an operation id trogonai issued itself is an admissible operation id"
)]
fn issued_operation_id(invocation_id: &str, source: OperationIdentitySource, epoch: u64) -> OperationId {
    let issued = BoundOperationId::issued(invocation_id, source.into(), epoch).to_string();
    OperationId::new(issued).expect("an operation id trogonai issued itself")
}

#[cfg(test)]
mod tests;
