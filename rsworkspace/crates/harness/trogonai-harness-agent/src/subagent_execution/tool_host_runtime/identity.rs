//! Answering a subagent approval, and applying the relationship change one
//! stands for.
//!
//! The two failing outcomes are not symmetric, and the asymmetry is the whole
//! design. A failure another attempt could get past hands the approval back and
//! leaves the identity alive. A failure no attempt could get past settles the
//! approval and retires the identity, because leaving it outstanding would stop
//! the same invocation from ever being asked again.

use trogonai_harness_permissions::PromptAnswer;
use trogonai_harness_subagent::approval_registry::{RegistryError, ResolveResult};
use trogonai_harness_subagent::command::{Command, RelationshipCommand, RelationshipInput};
use trogonai_harness_subagent::communication::ApprovalStatus;
use trogonai_harness_subagent::manager::{AdmittedIdentity, Context, Execution, RelationshipAuthorization};
use trogonai_harness_subagent::operation::ReceiptIdentity;
use trogonai_harness_subagent::tool_host::options::ApprovalResolveOptions;
use trogonai_harness_types::operation::{BoundOperationId, OperationAuthority, OperationSource};

use crate::subagent_execution::tool_host_runtime::runtime::Runtime;

use crate::subagent_execution::tool_host_runtime::constants::{
    APPROVAL_NOT_CONSUMED, IDENTITY_MISMATCH, INVALID_OPERATION_IDENTITY, OPERATION_IDENTITY_RETIRED,
};

impl Runtime<'_> {
    /// Takes somebody's answer to an approval this host is holding.
    ///
    /// A denial retires the operation the approval was asked under, because a
    /// refused operation is finished and leaving its issuance outstanding would
    /// stop the same invocation from ever being asked again. An answer the
    /// registry refuses does the same, but only once the child's own record
    /// confirms the approval really is settled: a refusal from a registry that
    /// has merely lost track of the request must not retire an operation that
    /// is still live.
    ///
    /// # Errors
    ///
    /// Whatever the registry refused the answer with, except that a cleanup
    /// that could not be written down is reported as
    /// [`RegistryError::CommitFailed`] whatever the registry said, because what
    /// the caller was told then outlived what durably landed.
    pub async fn resolve_approval(&self, options: &ApprovalResolveOptions) -> Result<ResolveResult, RegistryError> {
        let answered = self
            .approvals
            .resolve(
                self.host.tracer,
                &options.request_id,
                &options.child_id,
                options.decision,
                options.feedback.clone(),
                options.timestamp_ms,
            )
            .await;
        let answered = match answered {
            Ok(answered) => answered,
            Err(error) => {
                if self
                    .relationship_approval_is_terminal(&options.child_id, &options.request_id)
                    .await
                    .unwrap_or(false)
                {
                    self.complete_operation_identity(&options.request_id)
                        .await
                        .map_err(|_| RegistryError::CommitFailed)?;
                }
                return Err(error);
            }
        };
        match answered {
            ResolveResult::Accepted => {
                if options.decision == PromptAnswer::Deny {
                    self.complete_operation_identity(&options.request_id)
                        .await
                        .map_err(|_| RegistryError::CommitFailed)?;
                }
                Ok(ResolveResult::Accepted)
            }
            ResolveResult::Rejected => Ok(ResolveResult::Rejected),
            ResolveResult::RelationshipReady => self.continue_approved_relationship(options).await,
        }
    }

    /// Applies the relationship change an approval has just allowed.
    ///
    /// Nothing the approval carried is trusted. The continuation is read back
    /// off the child, checked against this host and against the name the answer
    /// arrived under, and checked again for whether the issuer still admits the
    /// operation, before a command is built at all. A change the manager did
    /// apply is confirmed by re-reading the continuation and finding it spent,
    /// so a commit whose landing was unknown is settled by what the record says
    /// rather than by what the call returned.
    ///
    /// # Why the prospective parent is passed unconditionally
    ///
    /// Command validation refuses a detach that names a parent, and every continuation records
    /// a parent, so a detach reaching here would be settled as one that can never apply rather
    /// than detaching anything. Anyone who relaxes either of those has to name the parent here
    /// only for the actions that take one.
    ///
    /// Allocation failure is not a modelled outcome in this workspace, so those arms collapse
    /// into [`RegistryError::CommitFailed`].
    ///
    /// # Errors
    ///
    /// [`RegistryError::StaleRequest`] when the continuation can never apply,
    /// and [`RegistryError::CommitFailed`] when it could apply later. Either
    /// way the approval has been settled or handed back before this returns.
    pub async fn continue_approved_relationship(
        &self,
        options: &ApprovalResolveOptions,
    ) -> Result<ResolveResult, RegistryError> {
        let continuation = match self
            .approvals
            .persistence()
            .load_relationship_continuation(&options.child_id, &options.request_id)
            .await
        {
            Ok(continuation) => continuation,
            Err(error) => {
                return Err(self.relationship_continuation_load_failed(options, error).await);
            }
        };

        if continuation.root_id != self.root_id || continuation.operation_id != options.request_id {
            return Err(self
                .terminalize_relationship_continuation(options, IDENTITY_MISMATCH)
                .await);
        }
        let Some(identity) = BoundOperationId::parse(continuation.operation_id.as_str()) else {
            return Err(self
                .terminalize_relationship_continuation(options, INVALID_OPERATION_IDENTITY)
                .await);
        };
        if identity.authority() != OperationAuthority::Manager
            || identity.source() != OperationSource::Model
            || identity.epoch() == 0
        {
            return Err(self
                .terminalize_relationship_continuation(options, INVALID_OPERATION_IDENTITY)
                .await);
        }
        if continuation.status == ApprovalStatus::Consumed {
            return self.finish_applied_relationship(options, continuation.action).await;
        }
        if continuation.status != ApprovalStatus::AllowedOnce {
            return Err(self
                .terminalize_relationship_continuation(options, IDENTITY_MISMATCH)
                .await);
        }

        let admitted = match self.operation_identity_outstanding(&continuation.operation_id).await {
            Ok(admitted) => admitted,
            Err(error) => {
                let outcome = error.to_string();
                return Err(self
                    .release_relationship_continuation(options, RegistryError::CommitFailed, &outcome)
                    .await);
            }
        };
        if !admitted {
            return Err(self
                .terminalize_relationship_continuation(options, OPERATION_IDENTITY_RETIRED)
                .await);
        }

        let command = match RelationshipCommand::validated(RelationshipInput {
            action: continuation.action,
            id: continuation.child_id.as_str().to_owned(),
            parent_id: Some(continuation.prospective_parent_id.as_str().to_owned()),
        }) {
            Ok(command) => Command::Relationship(command),
            Err(error) => {
                let outcome = error.to_string();
                return Err(self.terminalize_relationship_continuation(options, &outcome).await);
            }
        };

        let context = Context {
            operation_id: Some(continuation.operation_id.clone()),
            operation_identity: Some(AdmittedIdentity {
                identity: ReceiptIdentity {
                    source: identity.source().into(),
                    epoch: identity.epoch(),
                },
                admitted: true,
            }),
            relationship_authorization: RelationshipAuthorization::Approval(options.request_id.clone()),
            ..Context::new(self.root_id.clone(), options.timestamp_ms)
        };

        match self.manager.execute(self.host, &command, &context).await {
            Ok(Execution::Receipt(_)) => {
                let observed = match self
                    .approvals
                    .persistence()
                    .load_relationship_continuation(&options.child_id, &options.request_id)
                    .await
                {
                    Ok(observed) => observed,
                    Err(error) => {
                        return Err(self.relationship_continuation_load_failed(options, error).await);
                    }
                };
                if observed.status != ApprovalStatus::Consumed {
                    return Err(self
                        .release_relationship_continuation(options, RegistryError::CommitFailed, APPROVAL_NOT_CONSUMED)
                        .await);
                }
                self.finish_applied_relationship(options, continuation.action).await
            }
            Ok(Execution::Inspection(_)) => Err(self
                .terminalize_relationship_continuation(options, INVALID_OPERATION_IDENTITY)
                .await),
            Err(failure) => {
                let outcome = failure.code.label();
                if failure.retryable {
                    Err(self
                        .release_relationship_continuation(options, RegistryError::CommitFailed, outcome)
                        .await)
                } else {
                    Err(self.terminalize_relationship_continuation(options, outcome).await)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
