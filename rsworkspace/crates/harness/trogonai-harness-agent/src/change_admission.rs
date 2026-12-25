//! What a change to a file goes through before it may be made, whoever asked
//! for it: the model, or a program the model wrote.
//!
//! Both go through the functions here, in this order: the change is prepared
//! and staged against the workspace as it now stands, then judged, under the
//! authority in force and with what a person already refused this turn. One
//! copy of the sequence is what makes a program's edit no easier to make than
//! the model's own.

use std::cell::RefCell;
use std::future::Future;

use async_trait::async_trait;
use trogonai_harness_contracts::AdmittedToolInvocation;
use trogonai_harness_host::CancelToken;
use trogonai_harness_permissions::classification::{ReviewTurnContext, Verdict};
use trogonai_harness_tooling::CallTargetError;
use trogonai_harness_tooling::command_admission::{HumanApprovalProvenance, PermissionOutcome, ToolExecutionAuthority};
use trogonai_harness_tooling::mutation_call::PreparedFileMutationCall;
use trogonai_harness_tooling::tool_admission::CallPermissionIdentity;
use trogonai_harness_types::{StepId, ToolCall, TurnId};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::lifecycle::LifecycleContext;
use crate::live_authority::{ExactApproval, LiveAuthorityRequest};
use crate::runtime_deps::{LiveToolAuthorityProvider, ResolvedLiveToolAuthority};
use crate::step_run::{
    CallChange, CallFreshness, CallPermission, Revalidated, RevalidationFailedError, RevalidationRequest,
    call_freshness, revalidate_under_live_authority,
};
use crate::tool_admission::{PermissionRequestFailedError, TurnFileMutationDenials};
use crate::tool_batch::BatchRecording;
use crate::tool_contracts::LivePermissionRevalidation;
use crate::tool_preparation::{Preparation, PreparationConfig};

/// What a call a running tool makes in turn needs to change a file the way a
/// call of the model's own does.
#[derive(Clone, Copy)]
pub struct NestedChanges<'a> {
    /// What the change is prepared and judged against.
    pub preparation: &'a PreparationConfig<'a>,
    /// Who says what the turn may run, when something outside the runtime does.
    pub provider: Option<&'a dyn LiveToolAuthorityProvider>,
    /// The handlers a call is offered to before it runs.
    pub lifecycle: &'a LifecycleContext<'a>,
    /// The turn the calls belong to.
    pub turn: TurnId,
    /// The step that asked for the tool making them.
    pub step: StepId,
    /// The file changes a person has already refused this turn.
    pub denials: &'a RefCell<TurnFileMutationDenials>,
    /// Where a refusal by the authority in force is written down.
    pub recording: &'a BatchRecording<'a>,
}

/// A call as it stands before anybody is asked about it.
#[derive(Debug)]
pub enum StagedCall {
    /// It may be asked about, with the change it would make, if it is one.
    Ready(Option<Box<PreparedFileMutationCall>>),
    /// The entries the call was prepared with are no longer the ones it names.
    Stale,
    /// It cannot be made, for this reason.
    Refused(String),
}

/// Prepares `call`, and stages the change it asks for with the host that will
/// commit it, creating and writing nothing.
///
/// `max_result_bytes` has to be the bound the call is then run with: the host
/// commits a staged change only for the invocation it was staged under.
///
/// # Panics
///
/// Never in practice: arguments that prepared as a change are not empty, and
/// the result budget is held to at least the configured minimum.
pub async fn stage_call(
    call: &ToolCall,
    preparation: Option<&Preparation>,
    config: &PreparationConfig<'_>,
    turn: TurnId,
    max_result_bytes: usize,
) -> StagedCall {
    let prepared = match call_freshness(call, preparation, config).await {
        CallFreshness::Fresh(prepared) => prepared,
        CallFreshness::Stale => return StagedCall::Stale,
        CallFreshness::Refused(failure) => return StagedCall::Refused(failure.to_string()),
    };
    let Some(prepared) = prepared else {
        return StagedCall::Ready(None);
    };
    #[expect(
        clippy::expect_used,
        reason = "a prepared mutation was read from its JSON arguments, and JSON text is never empty"
    )]
    let input_bytes =
        std::num::NonZeroU64::new(call.arguments_json.len() as u64).expect("valid arguments are nonempty");
    #[expect(
        clippy::expect_used,
        reason = "the result budget is the default or a setting held to at least the configured minimum, never zero"
    )]
    let max_result_bytes = std::num::NonZeroU64::new(max_result_bytes as u64).expect("tool result budget is nonzero");
    let staged = match config.judgement.registry.get(&call.name) {
        Some(tool) => {
            tool.stage_file_mutation(
                call,
                config.judgement.context,
                AdmittedToolInvocation {
                    turn_id: turn,
                    input_bytes,
                    max_result_bytes,
                    deadline: None,
                },
            )
            .await
        }
        None => Ok(None),
    };
    let prepared = staged.and_then(|retained| match retained {
        Some(retained) => prepared
            .with_retained(retained)
            .map(Box::new)
            .map_err(|error| trogonai_harness_contracts::ToolError::Denied(error.to_string())),
        None => Ok(prepared),
    });
    match prepared {
        Ok(prepared) => StagedCall::Ready(Some(prepared)),
        Err(error) => StagedCall::Refused(error.to_string()),
    }
}

/// What reading the authority in force for one call is about.
///
/// Resolving them once per call and handing out [`LiveAuthorityRequest`]s from them is the same
/// values with the recomputation removed, and it keeps the second reading in the revalidation
/// loop asking about exactly what the first one asked about.
pub(crate) struct CallSubject<'a> {
    /// Who takes the reading.
    pub(crate) provider: &'a dyn LiveToolAuthorityProvider,
    /// Who the rules are asked about, for this call.
    identity: CallPermissionIdentity,
    /// What the rules are matched against.
    target: String,
    /// The workspace the action is judged inside.
    workspace_root: &'a WorkspaceRoot,
}

impl<'a> CallSubject<'a> {
    /// What one call's readings are about, when anybody is taking one.
    ///
    /// Nothing at all for a turn nobody outside is deciding for.
    ///
    /// # Errors
    ///
    /// Returns the resolution failure when the call has no target that can be
    /// matched against a rule at all.
    pub(crate) async fn of(
        provider: Option<&'a dyn LiveToolAuthorityProvider>,
        config: &PreparationConfig<'a>,
        call: &ToolCall,
        arguments: &serde_json::Value,
        change: &CallChange,
    ) -> Result<Option<Self>, PermissionRequestFailedError> {
        let Some(provider) = provider else {
            return Ok(None);
        };
        let judgement = config.judgement;
        let target = match change.prepared() {
            Some(prepared) => prepared.target_path().to_owned(),
            None => match judgement.live_authority_target(&call.name, arguments).await {
                Ok(target) => target.as_str().to_owned(),
                Err(CallTargetError::Target(failure)) => {
                    return Err(PermissionRequestFailedError::Target(failure));
                }
                Err(other) => return Err(PermissionRequestFailedError::Unavailable(other.to_string())),
            },
        };
        Ok(Some(Self {
            provider,
            identity: CallPermissionIdentity::of(judgement.registry, &call.name, arguments),
            target,
            workspace_root: judgement.command.workspace_root,
        }))
    }

    /// One reading's worth of what this call is about.
    pub(crate) const fn request<'call>(&'call self, call: &'call ToolCall) -> LiveAuthorityRequest<'call> {
        LiveAuthorityRequest {
            call,
            identity: &self.identity,
            workspace_root: self.workspace_root,
            target: self.target.as_str(),
        }
    }
}

/// Asking the same decider again, under whatever authority is in force now.
///
/// This is that, over the seam the first asking used.
pub(crate) struct ReaskThroughPermission<'a, 'grant> {
    /// The decider the first asking went through.
    pub(crate) permission: &'grant dyn CallPermission,
    /// The call being asked about again.
    pub(crate) call: &'a ToolCall,
    /// The change it would make, and the file it is judged against.
    pub(crate) change: &'grant CallChange,
    /// The turn a reviewer would be shown it against.
    pub(crate) review: Option<ReviewTurnContext<'a>>,
}

#[async_trait(?Send)]
impl<'grant> RevalidationRequest<'grant> for ReaskThroughPermission<'_, 'grant> {
    async fn ask(
        &self,
        refreshed: &ResolvedLiveToolAuthority,
        authority: ToolExecutionAuthority<'grant>,
        approval: ExactApproval,
    ) -> Result<Option<PermissionOutcome<'grant>>, PermissionRequestFailedError> {
        let revalidation = LivePermissionRevalidation::Action {
            authority,
            human_approval: approval.provenance(),
        };
        self.permission
            .decide(
                self.call,
                self.change,
                Some(refreshed),
                Some(&revalidation),
                self.review,
            )
            .await
            .map(Some)
    }
}

/// How one call is judged, besides the asking itself.
pub(crate) struct Judging<'a, 'grant> {
    /// The call.
    pub(crate) call: &'a ToolCall,
    /// The change it would make, if it is one.
    pub(crate) change: &'a CallChange,
    /// What the authority in force is read about, when anybody reads it.
    pub(crate) subject: Option<&'a CallSubject<'a>>,
    /// The generation of the authority the asking is judged under.
    pub(crate) generation: u64,
    /// How the call is asked about again when that authority moves.
    pub(crate) reask: &'a dyn RevalidationRequest<'grant>,
    /// The file changes a person has already refused this turn.
    pub(crate) denials: &'a RefCell<TurnFileMutationDenials>,
    /// Where a refusal by the authority in force is written down.
    pub(crate) recording: &'a BatchRecording<'a>,
    /// Whether the turn is still running.
    pub(crate) cancel: &'a CancelToken,
}

/// What judging one call came to.
pub(crate) enum Judged<'grant> {
    /// There is an answer.
    Answered {
        /// The answer that stands.
        outcome: Box<PermissionOutcome<'grant>>,
        /// What the person gave, carried across every asking.
        approval: ExactApproval,
        /// The freshest reading of the authority, when one was taken.
        refreshed: Option<Box<ResolvedLiveToolAuthority>>,
    },
    /// The turn was stopped while the call was being judged.
    Stopped,
}

/// Why no answer came back about a call.
#[derive(Debug)]
pub(crate) enum JudgingFailedError {
    /// The asking itself failed.
    Asking(PermissionRequestFailedError),
    /// The answer could not be checked against the authority in force.
    Revalidating(RevalidationFailedError),
}

impl<'grant> Judging<'_, 'grant> {
    /// Answers the call from what a person already refused, or by `ask`, and
    /// then holds that answer to the authority in force when it came back.
    pub(crate) async fn settle(
        self,
        ask: impl Future<Output = Result<PermissionOutcome<'grant>, PermissionRequestFailedError>>,
    ) -> Result<Judged<'grant>, JudgingFailedError> {
        let Judging {
            call,
            change,
            subject,
            generation,
            reask,
            denials,
            recording,
            cancel,
        } = self;
        let identity = change
            .prepared()
            .and_then(|prepared| prepared.external_action_identity());
        let preserved = identity.and_then(|identity| denials.borrow().preserved_outcome(identity));
        let outcome = match preserved {
            Some(outcome) => outcome,
            None => match ask.await {
                Ok(outcome) => outcome,
                Err(_) if cancel.is_cancelled() => return Ok(Judged::Stopped),
                Err(failure) => return Err(JudgingFailedError::Asking(failure)),
            },
        };
        if cancel.is_cancelled() {
            return Ok(Judged::Stopped);
        }
        let (outcome, approval, refreshed) = match subject {
            None => {
                let approval = ExactApproval::of(outcome.human_approval());
                (outcome, approval, None)
            }
            Some(subject) => match revalidate_under_live_authority(
                recording,
                Some(subject.provider),
                subject.request(call),
                reask,
                outcome,
                generation,
                None,
            )
            .await
            .map_err(JudgingFailedError::Revalidating)?
            {
                Revalidated::Stopped => return Ok(Judged::Stopped),
                Revalidated::Settled(settled) => (settled.outcome, settled.approval, settled.authority),
            },
        };
        if cancel.is_cancelled() {
            return Ok(Judged::Stopped);
        }
        if let Some(identity) = identity {
            denials.borrow_mut().remember_human_denial(identity, &outcome);
        }
        Ok(Judged::Answered {
            outcome: Box::new(outcome),
            approval,
            refreshed,
        })
    }
}

/// Who a host that commits a staged change is told approved it, for a call
/// admitted to change a file.
pub(crate) fn change_approver(
    authority: &ToolExecutionAuthority<'_>,
    human_approval: HumanApprovalProvenance,
    auto_review: Option<Verdict>,
) -> Option<trogonai_harness_contracts::MutationApprover> {
    matches!(authority, ToolExecutionAuthority::FileMutation(_)).then(|| human_approval.mutation_approver(auto_review))
}
