//! The production seam a step asks whether one of its calls may run.
//!
//! # Its caller
//!
//! [`crate::subagent_adapter::run`] builds one per child turn and hands it to
//! the dispatcher as the turn's `permission: &dyn CallPermission`. An earlier
//! revision of this note said no production site existed; it does now, at
//! `subagent_adapter.rs:806`.

use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use trogonai_harness_permissions::classification::ReviewTurnContext;

use async_trait::async_trait;
use trogonai_harness_contracts::{DenialReason, PermissionMode, RuleDecision};
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_permissions::approval_policy::{
    ApprovalContext, ApprovalDecisionPolicy, ApprovalOrigin, ApprovalPolicyDecision,
};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_permissions::session_state::{ConfirmedDecision, SessionPermissions};
use trogonai_harness_permissions::suggestion::GrantBreadth;
use trogonai_harness_permissions::target::{CallTarget, TargetKind};
use trogonai_harness_permissions::{PermissionRequest, PromptFailed, PromptResponse, Prompter, SessionGrant};
use trogonai_harness_tooling::command_admission::{
    CommandExecutionAuthority, HumanApprovalProvenance, PermissionOutcome, PermissionRequirement,
    ShellAuthorizationSource, ToolExecutionAuthority,
};
use trogonai_harness_tooling::mutation_permission::{AnsweredChange, escalate_file_mutation};
use trogonai_harness_tooling::permission_identity::authorization_file_mutation_rule_key;
use trogonai_harness_tooling::revalidation::revalidate_live_action_recording_origin;
use trogonai_harness_tooling::tool_admission::CallPermissionIdentity;
use trogonai_harness_tooling::{
    AutomaticReview, CallJudgement, CallTargetError, HostSandboxDefault, ResolvedAdmission, ResolvedAdmissionError,
    RevalidationError, revalidate_live_action,
};
use trogonai_harness_types::chat::ToolCall;
use trogonai_harness_workspace::AccessScope;

use crate::runtime_deps::{GrantPropagation, ResolvedLiveToolAuthority};
use crate::step_run::{CallChange, CallPermission};
use crate::tool_admission::{
    PermissionRequestFailedError, PermissionTrace, TargetClass, apply_initial_session_grants,
    classify_permission_target, request_tool_permission_traced,
};
use crate::tool_contracts::LivePermissionRevalidation;

enum FilePrompt<'a> {
    Initial {
        prompter: &'a dyn Prompter,
        requires_escalation: &'a dyn Fn() -> bool,
    },
    Escalated {
        prompter: &'a dyn Prompter,
        generation: Option<u64>,
    },
}

#[async_trait(?Send)]
impl Prompter for FilePrompt<'_> {
    async fn request(
        &self,
        request: PermissionRequest,
        call: &ToolCall,
        review: Option<&trogonai_harness_text::FileReview<'_>>,
        grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailed> {
        match self {
            Self::Initial {
                prompter,
                requires_escalation,
            } => {
                prompter
                    .request_with_grant_check(request, call, review, grant_offer, *requires_escalation)
                    .await
            }
            Self::Escalated { prompter, generation } => {
                // The explanation is part of the durable request fingerprint. Retries
                // of this second question must still have the same identity.
                let mut explanation = String::from("Host policy requires fresh approval for this file change.");
                if let Some(generation) = generation {
                    explanation = format!("Permissions changed (revision {generation}). {explanation}");
                }
                let request = request
                    .explaining(explanation)
                    .map_err(|error| PromptFailed::Broken(error.to_string()))?;
                prompter.request(request, call, review, grant_offer).await
            }
        }
    }
}

/// Everything one turn's calls are judged against, kept for the turn's life.
///
/// Built once per turn and asked about every call in it, which is why the
/// grants it keeps live behind a lock rather than a plain field:
/// [`CallPermission::decide`] takes `&self`, and an "always" answer to one
/// call has to be visible to the next call this turn asks about, not just the
/// one that earned it.
pub struct TurnCallPermission<'a> {
    /// What the call is reduced to before any rule is read.
    pub judgement: &'a CallJudgement<'a>,
    /// The rules the user wrote down.
    pub rules: &'a PermissionRuleSet,
    /// The directories this session may reach.
    pub scope: &'a AccessScope,
    /// What a person already answered in this session, when anything was
    /// recorded.
    pub state: Option<&'a SessionPermissions>,
    /// The reviewer the last rung puts an escalated call to.
    pub review: &'a AutomaticReview<'a>,
    /// What the host does about a command nothing else settled.
    pub sandbox_default: HostSandboxDefault,
    /// The mode the session is running under.
    pub mode: PermissionMode,
    /// The approvals this turn has kept so far, widened as "always" answers
    /// come in.
    grants: Mutex<SessionGrants>,
    /// Where a kept grant goes once the turn has kept it.
    pub propagation: &'a dyn GrantPropagation,
    /// Where this turn's asking is written down.
    pub tracer: &'a Tracer,
    /// What that record is filed under.
    pub trace_context: TraceContext,
    /// An optional host policy that can narrow an admitted decision.
    approval_policy: Option<&'a dyn ApprovalDecisionPolicy>,
}

impl<'a> TurnCallPermission<'a> {
    /// A turn that starts from `starting_grants`, kept nowhere else yet.
    #[must_use]
    #[expect(clippy::too_many_arguments, reason = "one field per seam it composes")]
    pub fn new(
        judgement: &'a CallJudgement<'a>,
        rules: &'a PermissionRuleSet,
        scope: &'a AccessScope,
        state: Option<&'a SessionPermissions>,
        review: &'a AutomaticReview<'a>,
        sandbox_default: HostSandboxDefault,
        mode: PermissionMode,
        starting_grants: SessionGrants,
        propagation: &'a dyn GrantPropagation,
        tracer: &'a Tracer,
        trace_context: TraceContext,
    ) -> Self {
        Self {
            judgement,
            rules,
            scope,
            state,
            review,
            sandbox_default,
            mode,
            grants: Mutex::new(starting_grants),
            propagation,
            tracer,
            trace_context,
            approval_policy: None,
        }
    }

    /// Narrows admitted decisions with a host policy, when one is supplied.
    ///
    /// The policy is consulted only after the ladder admits a call. It can require a fresh
    /// revalidation or a human escalation, and it cannot turn a refusal into an admission.
    #[must_use]
    pub fn with_approval_policy(mut self, policy: &'a dyn ApprovalDecisionPolicy) -> Self {
        self.approval_policy = Some(policy);
        self
    }

    /// A snapshot of what this turn has kept so far.
    #[must_use]
    pub fn kept_grants(&self) -> SessionGrants {
        self.grants.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The directory an outside target lives in: the target itself when it is
    /// a directory, otherwise its parent.
    ///
    /// Ordinary calls carry no proof of what they name the way a prepared
    /// file mutation does, so this asks the host rather than reading a proof
    /// nobody built. A host that cannot answer is treated as "no directory
    /// there", which only narrows the offer to the target's parent -- it
    /// never widens anything a person did not earn.
    async fn holder(&self, target: &Path) -> Option<PathBuf> {
        match self.judgement.context.host.files().metadata(target).await {
            Ok(metadata) if metadata.is_dir => Some(target.to_path_buf()),
            _ => target.parent().map(Path::to_path_buf),
        }
    }

    /// Widens this turn's kept grants to whatever an "always" answer covers.
    async fn keep_always_answer(&self, call: &ToolCall, arguments: &serde_json::Value, target: &CallTarget) {
        let identity = CallPermissionIdentity::of(self.judgement.registry, &call.name, arguments);
        let kind = TargetKind::from(identity.target());
        let holder = self.holder(Path::new(target.as_str())).await;
        let breadth = GrantBreadth::resolve(
            kind,
            Some(self.scope.primary().as_path()),
            Path::new(target.as_str()),
            holder.as_deref(),
        );
        let mut widened = self.grants.lock().unwrap_or_else(PoisonError::into_inner).clone();
        apply_initial_session_grants(&mut widened, self.propagation, &identity, target.as_str(), &breadth).await;
        *self.grants.lock().unwrap_or_else(PoisonError::into_inner) = widened;
    }
}

/// How the ladder admitted a call, for a host approval policy.
fn approval_origin(
    admission: &ResolvedAdmission<'_>,
    authority: &ToolExecutionAuthority<'_>,
    human_approval: HumanApprovalProvenance,
    reviewed: bool,
    origin: ApprovalOrigin,
) -> ApprovalOrigin {
    match human_approval {
        HumanApprovalProvenance::Once => return ApprovalOrigin::HumanOnce,
        HumanApprovalProvenance::Always => return ApprovalOrigin::HumanAlways,
        HumanApprovalProvenance::None => {}
    }
    if let ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::ShellAllowed { source, .. }) = authority {
        return match source {
            ShellAuthorizationSource::ConfiguredRule => ApprovalOrigin::ConfiguredRule,
            ShellAuthorizationSource::SessionState | ShellAuthorizationSource::SessionGrant => {
                ApprovalOrigin::RememberedDecision
            }
            ShellAuthorizationSource::InteractiveOnce => ApprovalOrigin::HumanOnce,
            ShellAuthorizationSource::InteractiveAlways => ApprovalOrigin::HumanAlways,
            ShellAuthorizationSource::AutoMode => ApprovalOrigin::AutomaticMode,
            ShellAuthorizationSource::AutoClassifier => ApprovalOrigin::AutomaticReview,
            ShellAuthorizationSource::Yolo => ApprovalOrigin::Yolo,
            ShellAuthorizationSource::JsHost => ApprovalOrigin::HostAuthority,
        };
    }
    if matches!(
        authority,
        ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::DirectOnly(_))
    ) {
        return ApprovalOrigin::BuiltIn;
    }
    if reviewed {
        return ApprovalOrigin::AutomaticReview;
    }
    if origin != ApprovalOrigin::Unknown {
        return origin;
    }
    if admission.mode != PermissionMode::Yolo
        && let ToolExecutionAuthority::FileMutation(authorization) = authority
    {
        let targets = authorization.policy_targets().items();
        if admission.state.is_some_and(|state| {
            !state.rules().is_empty()
                && authorization_file_mutation_rule_key(authorization)
                    .ok()
                    .flatten()
                    .is_some_and(|key| state.decide(&key) == Some(ConfirmedDecision::Allow))
        }) || targets
            .iter()
            .any(|target| target.rule != RuleDecision::Allow && target.session_grant_allowed)
        {
            return ApprovalOrigin::RememberedDecision;
        }
        if targets.iter().all(|target| target.rule == RuleDecision::Allow) {
            return ApprovalOrigin::ConfiguredRule;
        }
    }
    match admission.mode {
        PermissionMode::Auto => ApprovalOrigin::AutomaticMode,
        PermissionMode::Ask => ApprovalOrigin::ConfiguredRule,
        PermissionMode::Yolo => ApprovalOrigin::Yolo,
    }
}

/// Keeps the feedback from the admitted outcome when a revalidation returned none.
pub(crate) fn restore_feedback<'mutation>(
    outcome: PermissionOutcome<'mutation>,
    feedback: Option<String>,
) -> PermissionOutcome<'mutation> {
    if outcome.feedback().is_none() && feedback.is_some() {
        outcome.with_feedback(feedback)
    } else {
        outcome
    }
}

/// Turns a failure to settle a call into what [`CallPermission::decide`]'s
/// caller reads.
///
/// [`ResolvedAdmissionError::FileMutationNotPrepared`] is unreachable from an
/// ordinary call -- `ResolvedAdmission::outcome` turns a mutation away before
/// the ladder is asked -- but a caller that reached it anyway gets a decision
/// failure rather than a panic, same as the one other variant this cannot
/// name precisely.
fn map_resolution_failure(error: ResolvedAdmissionError) -> PermissionRequestFailedError {
    match error {
        ResolvedAdmissionError::Target(CallTargetError::Target(target)) => PermissionRequestFailedError::Target(target),
        other => PermissionRequestFailedError::Unavailable(other.to_string()),
    }
}

/// What a person already answered about a change to a file, if anything.
///
/// Only the action arm can carry a change: a sandbox is widened around a command, never around
/// a write.
const fn answered_change<'a>(revalidation: Option<&'a LivePermissionRevalidation<'a>>) -> Option<AnsweredChange<'a>> {
    match revalidation {
        Some(LivePermissionRevalidation::Action {
            authority,
            human_approval,
        }) => Some(AnsweredChange {
            authority,
            human_approval: *human_approval,
        }),
        None => None,
    }
}

/// Turns a failure to re-read a held action into what the caller reads.
///
/// A re-asking can fail in one more way than a first asking: the action it is
/// carrying may no longer describe the call, which the ordinary ladder has no
/// arm for.
fn map_revalidation_failure(error: RevalidationError) -> PermissionRequestFailedError {
    match error {
        RevalidationError::Admission(admission) => map_resolution_failure(admission),
        RevalidationError::Target(CallTargetError::Target(target)) => PermissionRequestFailedError::Target(target),
        other => PermissionRequestFailedError::Unavailable(other.to_string()),
    }
}

#[async_trait(?Send)]
impl CallPermission for TurnCallPermission<'_> {
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant CallChange,
        authority: Option<&ResolvedLiveToolAuthority>,
        revalidation: Option<&LivePermissionRevalidation<'grant>>,
        review: Option<ReviewTurnContext<'_>>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        self.decide_asking(call, change, authority, revalidation, review, None)
            .await
    }

    async fn decide_nested<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant CallChange,
        existence: &dyn trogonai_harness_tooling::call_target::DynamicToolCatalog,
        authority: Option<&ResolvedLiveToolAuthority>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        self.decide_nested_asking(call, change, existence, authority, None)
            .await
    }
}

impl TurnCallPermission<'_> {
    /// Applies an optional host policy to an admitted decision.
    ///
    /// Revalidation re-reads the current rules, grants, session state, and exact authority. It
    /// never executes the tool or replays an effect, and any refusal from the re-read stands.
    #[expect(
        clippy::too_many_arguments,
        reason = "one argument per input the revalidation needs to re-read the same call"
    )]
    async fn apply_approval_policy<'grant>(
        &'grant self,
        admission: &ResolvedAdmission<'_>,
        call: &ToolCall,
        arguments: &serde_json::Value,
        resolved_origin: ApprovalOrigin,
        change: &'grant CallChange,
        review: Option<ReviewTurnContext<'_>>,
        revalidated: bool,
        prompt: Option<(&dyn trogonai_harness_permissions::prompter::Prompter, u64)>,
        outcome: PermissionOutcome<'grant>,
        grant_decision: Option<ApprovalPolicyDecision>,
        refreshed_generation: Option<u64>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        let Some(policy) = self.approval_policy else {
            return Ok(outcome);
        };
        let PermissionOutcome::Admitted {
            authority,
            human_approval,
            feedback,
            auto_review,
        } = outcome
        else {
            return Ok(outcome);
        };
        let origin = approval_origin(
            admission,
            &authority,
            human_approval,
            auto_review.is_some(),
            resolved_origin,
        );
        let tool_risk = admission
            .judgement
            .registry
            .get(&call.name)
            .map(|tool| tool.spec().risk);
        let decision = grant_decision
            .filter(|_| origin == ApprovalOrigin::HumanAlways)
            .unwrap_or_else(|| {
                policy.decide(&ApprovalContext {
                    tool_name: &call.name,
                    tool_risk,
                    origin,
                    mode: admission.mode,
                    review: auto_review.as_ref(),
                    revalidated,
                })
            });
        let decision = match (decision, revalidated) {
            (ApprovalPolicyDecision::Revalidate, true) => ApprovalPolicyDecision::Accept,
            // The initial one-shot prompt already asked about this exact change. A second
            // request would replay the same durable child approval ID.
            (ApprovalPolicyDecision::Escalate, false)
                if prompt.is_some()
                    && human_approval == HumanApprovalProvenance::Once
                    && matches!(&authority, ToolExecutionAuthority::FileMutation(file)
                        if file.change().is_some() && file.grant_offer().is_some()) =>
            {
                ApprovalPolicyDecision::Accept
            }
            (decision, _) => decision,
        };
        match decision {
            ApprovalPolicyDecision::Accept => Ok(PermissionOutcome::Admitted {
                authority,
                human_approval,
                feedback,
                auto_review,
            }),
            ApprovalPolicyDecision::Escalate => {
                if let (ToolExecutionAuthority::FileMutation(authorization), Some((prompter, id))) = (authority, prompt)
                {
                    let renewed = FilePrompt::Escalated {
                        prompter,
                        generation: refreshed_generation,
                    };
                    let prompter = if human_approval == HumanApprovalProvenance::None {
                        prompter
                    } else {
                        &renewed
                    };
                    let answered = escalate_file_mutation(admission, call, *authorization, change.held(), prompter, id)
                        .await
                        .map_err(|error| PermissionRequestFailedError::Unavailable(error.to_string()))?;
                    return Ok(restore_feedback(answered, feedback).with_auto_review(auto_review));
                }
                Ok(PermissionOutcome::Refused {
                    denial: DenialReason::PermissionRequired,
                    requirement: Some(PermissionRequirement::ApprovalRequired),
                    tool_failure: None,
                    feedback,
                    auto_review,
                    rule: None,
                })
            }
            ApprovalPolicyDecision::Revalidate => {
                if let Some(prepared) = change.prepared() {
                    let answered = AnsweredChange {
                        authority: &authority,
                        human_approval,
                    };
                    let refreshed =
                        trogonai_harness_tooling::mutation_permission::prepared_file_mutation_permission_asking(
                            admission,
                            call,
                            prepared.clone(),
                            change.held(),
                            review,
                            Some(&answered),
                            prompt,
                        )
                        .await
                        .map_err(|error| PermissionRequestFailedError::Unavailable(error.to_string()))?;
                    return Ok(restore_feedback(refreshed, feedback));
                }
                let refreshed = revalidate_live_action(admission, call, arguments, review, &authority, human_approval)
                    .await
                    .map_err(map_revalidation_failure)?;
                Ok(restore_feedback(refreshed, feedback))
            }
        }
    }

    /// Decides a mutation while retaining its exact authorization through an interactive answer.
    pub async fn decide_asking<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant CallChange,
        authority: Option<&ResolvedLiveToolAuthority>,
        revalidation: Option<&LivePermissionRevalidation<'grant>>,
        review: Option<ReviewTurnContext<'_>>,
        prompt: Option<(&dyn trogonai_harness_permissions::prompter::Prompter, u64)>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        self.decide_judged(self.judgement, call, change, authority, revalidation, review, prompt)
            .await
    }

    /// Decides a call a running tool makes in turn, putting a change to a file
    /// that needs a person to `prompt` with its difference, as
    /// [`Self::decide_asking`] does for a direct one.
    pub async fn decide_nested_asking<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant CallChange,
        existence: &dyn trogonai_harness_tooling::call_target::DynamicToolCatalog,
        authority: Option<&ResolvedLiveToolAuthority>,
        prompt: Option<(&dyn trogonai_harness_permissions::prompter::Prompter, u64)>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        let judgement = self.judgement.judging_by(existence);
        // A program's call has no assistant message of its own for a
        // reviewer to be shown, so only a person can be asked about it.
        self.decide_judged(&judgement, call, change, authority, None, None, prompt)
            .await
    }

    /// The ladder itself, judging the call by `judgement`.
    #[expect(
        clippy::too_many_arguments,
        reason = "one argument per input the ladder settles a call against, each forwarded \
                  unchanged from a caller that holds it"
    )]
    async fn decide_judged<'grant>(
        &'grant self,
        judgement: &CallJudgement<'_>,
        call: &ToolCall,
        change: &'grant CallChange,
        authority: Option<&ResolvedLiveToolAuthority>,
        revalidation: Option<&LivePermissionRevalidation<'grant>>,
        review: Option<ReviewTurnContext<'_>>,
        prompt: Option<(&dyn trogonai_harness_permissions::prompter::Prompter, u64)>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        let live = authority.map(|resolved| &resolved.authority);
        let arguments =
            serde_json::from_str::<serde_json::Value>(&call.arguments_json).unwrap_or(serde_json::Value::Null);
        let target = judgement.target(&call.name, &arguments).await;
        let workspace_root = self.scope.primary().as_path();
        let target_class = match &target {
            Ok(resolved) => classify_permission_target(Ok(resolved.as_str()), workspace_root),
            Err(CallTargetError::Target(error)) => classify_permission_target(Err(error), workspace_root),
            Err(_) => TargetClass::Unknown,
        };
        let (grants_snapshot, local_grant_count) = {
            let guard = self.grants.lock().unwrap_or_else(PoisonError::into_inner);
            (guard.clone(), guard.grants().len())
        };
        let mode = live.map_or(self.mode, |authority| authority.permission_mode);
        let admission = ResolvedAdmission {
            judgement,
            rules: live.map_or(self.rules, |authority| &authority.rules),
            scope: self.scope,
            grants: live.map_or(&grants_snapshot, |authority| &authority.grants),
            state: live.map_or(self.state, |authority| authority.permission_state.as_deref()),
            answered_now: None,
            review: self.review,
            sandbox_default: self.sandbox_default,
            mode,
        };
        let trace = PermissionTrace {
            tracer: self.tracer,
            trace_context: self.trace_context,
            call,
            mode,
            local_grant_count,
            target_class,
        };
        let outcome = request_tool_permission_traced(&trace, async {
            let revalidated = revalidation.is_some();
            let mut origin = ApprovalOrigin::Unknown;
            let grant_decision = OnceCell::new();
            let decided = if let Some(prepared) = change.prepared() {
                let requires_escalation = || {
                    self.approval_policy.is_some_and(|policy| {
                        *grant_decision.get_or_init(|| {
                            policy.decide(&ApprovalContext {
                                tool_name: &call.name,
                                tool_risk: judgement.registry.get(&call.name).map(|tool| tool.spec().risk),
                                origin: ApprovalOrigin::HumanAlways,
                                mode,
                                review: None,
                                revalidated,
                            })
                        }) == ApprovalPolicyDecision::Escalate
                    })
                };
                let initial = prompt.filter(|_| self.approval_policy.is_some()).map(|(prompter, id)| {
                    (
                        FilePrompt::Initial {
                            prompter,
                            requires_escalation: &requires_escalation,
                        },
                        id,
                    )
                });
                trogonai_harness_tooling::mutation_permission::prepared_file_mutation_permission_asking(
                    &admission,
                    call,
                    prepared.clone(),
                    change.held(),
                    review,
                    answered_change(revalidation).as_ref(),
                    initial
                        .as_ref()
                        .map(|(prompter, id)| (prompter as &dyn Prompter, *id))
                        .or(prompt),
                )
                .await
                .map_err(|error| PermissionRequestFailedError::Unavailable(error.to_string()))?
            } else {
                match revalidation {
                    Some(LivePermissionRevalidation::Action {
                        authority,
                        human_approval,
                    }) => revalidate_live_action_recording_origin(
                        &admission,
                        call,
                        &arguments,
                        review,
                        authority,
                        *human_approval,
                        &mut origin,
                    )
                    .await
                    .map_err(map_revalidation_failure)?,
                    None => admission
                        .outcome_recording_origin(call, &arguments, review, &mut origin)
                        .await
                        .map_err(map_resolution_failure)?,
                }
            };
            self.apply_approval_policy(
                &admission,
                call,
                &arguments,
                origin,
                change,
                review,
                revalidated,
                prompt,
                decided,
                grant_decision.into_inner(),
                revalidation.and(live).map(|authority| authority.generation),
            )
            .await
        })
        .await?;
        if live.is_none() && revalidation.is_none() && outcome.human_approval() == HumanApprovalProvenance::Always {
            if let Some(trogonai_harness_tooling::command_admission::ToolExecutionAuthority::FileMutation(
                authorization,
            )) = outcome.execution_authority()
            {
                let offer = authorization
                    .grant_offer()
                    .filter(|offer| !offer.grants().is_empty())
                    .ok_or_else(|| {
                        PermissionRequestFailedError::Unavailable(
                            "the file approval did not offer a persistent grant".into(),
                        )
                    })?;
                let mut widened = self.kept_grants();
                crate::tool_admission::apply_frozen_file_mutation_session_grants(
                    &mut widened,
                    self.propagation,
                    offer.grants(),
                )
                .await;
                *self.grants.lock().unwrap_or_else(PoisonError::into_inner) = widened;
            } else if let Ok(target) = &target {
                self.keep_always_answer(call, &arguments, target).await;
            }
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests;
