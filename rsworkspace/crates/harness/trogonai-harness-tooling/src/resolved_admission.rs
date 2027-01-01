//! The whole ladder a call that is not a change to a file goes down.

use trogonai_harness_contracts::{DenialReason, PermissionMode, RuleDecision};
use trogonai_harness_host::trace_log;
use trogonai_harness_permissions::approval_policy::ApprovalOrigin;
use trogonai_harness_permissions::classification::ReviewTurnContext;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_permissions::rule_match::rule_for;
use trogonai_harness_permissions::session_state::{ConfirmedDecision, SessionPermissions};
use trogonai_harness_permissions::target::{CallTargets, TargetKind, reaches_outside_the_workspace};
use trogonai_harness_types::ToolCall;
use trogonai_harness_workspace::AccessScope;

use crate::auto_review::creation_may_bypass_auto_review;
use crate::automatic_review::AutomaticReview;
use crate::call_target::{CallJudgement, CallTargetError};
use crate::command_admission::{
    CommandContext, HumanApprovalProvenance, PermissionOutcome, PermissionRequirement, ShellAuthorizationSource,
};
use crate::ordinary_admission::OrdinaryAdmission;
use crate::permission_identity::{CallSubject, call_rule_key};
use crate::permission_outcome::{ordinary_outcome, outcome_for_decision, shell_outcome};
use crate::proven_bindings::command_runs_repository_programs;
use crate::read_reach::ReadReach;
use crate::review_request::ReviewSubject;
use crate::run_command::run_command_context;
use crate::shell_snapshot;
use crate::target_resolution::{resolution_failure_message, resolution_refuses_call};
use crate::tool_admission::CallAdmission;
use crate::vision_path::{bound_to_vision_paths, vision_path_execution_authority, vision_path_permission_targets};

mod constants;
use constants::TRACE_SCOPE;

/// The session's grants, less the shell approvals a change to the startup
/// files has retired since they were given.
fn current_grants(grants: &SessionGrants, runs_command: bool, reload: bool) -> SessionGrants {
    if runs_command && reload {
        return grants.current(|_| false);
    }
    let Some(owner) = shell_snapshot::installed() else {
        return grants.clone();
    };
    if runs_command {
        owner.check_startup_files();
    }
    grants.current(|pattern| owner.shell_grant_current(pattern))
}

/// Whether a command call asks for the startup files to be read afresh, which
/// changes what it means enough that no earlier approval covers it.
fn requests_reload(arguments: &serde_json::Value) -> bool {
    arguments.get("reload").and_then(serde_json::Value::as_bool) == Some(true)
}

/// What this host does about a command nothing else settled.
///
/// Only one of the three values does anything here: a host that runs commands inside a sandbox
/// of its own has already contained them, so a command that got this far may go ahead on the
/// sandbox's authority. The other two leave the call to the rest of the ladder, and are told
/// apart by the surface that prompts rather than by this file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostSandboxDefault {
    /// The host offers no sandbox, so a command is settled on its own merits.
    #[default]
    None,
    /// The host runs every command sandboxed to the workspace already.
    AllowSandboxed,
    /// The host has a sandbox and wants a person asked before it is used.
    Prompt,
}

/// Why a call could not be put down this ladder at all.
#[derive(Debug, thiserror::Error)]
pub enum ResolvedAdmissionError {
    /// A change to a file is admitted as the change, not as the call.
    ///
    /// A caller holding a change and taking it here anyway gets this.
    #[error("a file mutation is admitted as its prepared change, not as its call")]
    FileMutationNotPrepared,
    /// The call could not be reduced to anything the rules can be read against,
    /// in a way that neither refuses it nor explains itself to the model.
    #[error(transparent)]
    Target(#[from] CallTargetError),
}

/// Everything the ladder consults, for a session whose answers are already in
/// hand.
///
/// Here the answers are a borrowed value, so a caller holding a provider awaits it once and
/// builds one of these; the two-function split has nothing left to do.
///
/// Copied rather than borrowed, because every field is already a borrow: a
/// caller re-reading the same policy against a wider set of grants builds a
/// second one out of the first rather than threading each field through by
/// hand.
#[derive(Clone, Copy)]
pub struct ResolvedAdmission<'a> {
    /// What the call is reduced to before any rule is read.
    pub judgement: &'a CallJudgement<'a>,
    /// The rules the user wrote down.
    pub rules: &'a PermissionRuleSet,
    /// The directories this session may reach. Its primary root is what a
    /// relative pattern in a rule is written against.
    pub scope: &'a AccessScope,
    /// The approvals given during this turn, which a re-reading of the policy
    /// for one already-approved call adds to.
    pub grants: &'a SessionGrants,
    /// What a person already answered in this session, when anything was
    /// recorded.
    pub state: Option<&'a SessionPermissions>,
    /// What a person answered about this very call just now, when the ladder
    /// is read again to carry their answer.
    ///
    /// Kept apart from `grants`: an answer given now was given with this call's
    /// repository programs in front of them, where one remembered from earlier
    /// was not.
    pub answered_now: Option<&'a SessionGrants>,
    /// The reviewer the last rung puts the call to, and where the ladder traces.
    pub review: &'a AutomaticReview<'a>,
    /// What the host does about a command nothing else settled.
    pub sandbox_default: HostSandboxDefault,
    /// The mode the session is running under.
    pub mode: PermissionMode,
}

impl ResolvedAdmission<'_> {
    /// What this call may do, or why it may not.
    ///
    /// `review_turn` is the model turn the call came from. In automatic mode, a
    /// call nothing else settles is put to the reviewer against it; without one
    /// the reviewer cannot be asked, and a person is asked instead.
    ///
    /// # Errors
    ///
    /// Returns [`ResolvedAdmissionError::FileMutationNotPrepared`] for a call
    /// whose tool declares a change to a file, and [`ResolvedAdmissionError::Target`] when the call names
    /// something that cannot be resolved and the failure is neither a refusal
    /// nor something the model can be told about.
    pub async fn outcome<'mutation>(
        &self,
        call: &ToolCall,
        arguments: &serde_json::Value,
        review_turn: Option<ReviewTurnContext<'_>>,
    ) -> Result<PermissionOutcome<'mutation>, ResolvedAdmissionError> {
        let mut origin = ApprovalOrigin::Unknown;
        self.outcome_recording_origin(call, arguments, review_turn, &mut origin)
            .await
    }

    /// Records rule and session decisions against the exact targets used for admission.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::outcome`].
    pub async fn outcome_recording_origin<'mutation>(
        &self,
        call: &ToolCall,
        arguments: &serde_json::Value,
        review_turn: Option<ReviewTurnContext<'_>>,
        origin: &mut ApprovalOrigin,
    ) -> Result<PermissionOutcome<'mutation>, ResolvedAdmissionError> {
        *origin = ApprovalOrigin::Unknown;
        let registry = self.judgement.registry;
        if registry.declares_file_mutation(&call.name) {
            return Err(ResolvedAdmissionError::FileMutationNotPrepared);
        }
        let admission = CallAdmission::of(registry, &call.name, arguments);
        let dynamic = !admission.is_registered() && self.judgement.dynamic.is_available(&call.name).await;
        let runs_command = admission.identity().is_command();
        if !admission.is_registered() && !dynamic && !runs_command {
            return Ok(ordinary_outcome(HumanApprovalProvenance::None));
        }

        let tool = admission.identity();
        let kind = TargetKind::from(admission.identity().target());
        let targets = match self.judgement.targets(&call.name, arguments).await {
            Ok(targets) => targets,
            Err(error) => return self.resolution_failure(call, error),
        };

        let files = self.judgement.context.host.files();
        let vision = match vision_path_execution_authority(files, call, &targets).await {
            Ok(vision) => vision,
            Err(unusable) => return Ok(PermissionOutcome::tool_failure(unusable.to_string())),
        };
        let vision_targets = vision.as_ref().and_then(vision_path_permission_targets);
        let policy_targets = vision_targets.as_ref().unwrap_or(&targets);

        if self.mode == PermissionMode::Yolo {
            return Ok(bound_to_vision_paths(
                self.decided(call, arguments, ShellAuthorizationSource::Yolo).await,
                vision,
            ));
        }

        let command = self.command_context(call, arguments, runs_command).await;
        let runs_repository_programs = self.runs_repository_programs(command.as_ref()).await;
        let mut considered = match runs_repository_programs {
            true => self.grants.current(|_| false),
            false => self.grants.clone(),
        };
        for grant in self.answered_now.map_or(&[][..], SessionGrants::grants) {
            considered.allow(grant.clone());
        }
        let grants = current_grants(&considered, runs_command, requests_reload(arguments));
        let mut configured_ask = false;
        let mut all_by_rule = true;
        let mut used_grant = false;
        for entry in policy_targets.iter() {
            let matched = rule_for(self.rules, self.scope.primary(), tool, &entry.target, kind);
            match matched.map_or(RuleDecision::None, PermissionRule::decision) {
                RuleDecision::Deny => {
                    return Ok(PermissionOutcome::refused_by_rule(matched.map(PermissionRule::denying)));
                }
                RuleDecision::Allow => {}
                RuleDecision::Ask => {
                    if grants.allows(tool, entry.target.as_str()) {
                        used_grant = true;
                    } else {
                        configured_ask = true;
                    }
                }
                RuleDecision::None => all_by_rule = false,
            }
        }

        if let Some(decision) = self.confirmed(call, &targets, command.as_ref()) {
            match decision {
                ConfirmedDecision::Deny => {
                    return Ok(PermissionOutcome::refused(DenialReason::PolicyDenied));
                }
                ConfirmedDecision::Allow if runs_repository_programs => {}
                ConfirmedDecision::Allow => {
                    *origin = ApprovalOrigin::RememberedDecision;
                    return Ok(bound_to_vision_paths(
                        self.decided(call, arguments, ShellAuthorizationSource::SessionState)
                            .await,
                        vision,
                    ));
                }
            }
        }

        if configured_ask {
            self.trace_unavailable(call, "configured_rule_ask");
            return Ok(PermissionOutcome::Refused {
                denial: DenialReason::PermissionRequired,
                requirement: Some(PermissionRequirement::ConfiguredRule),
                tool_failure: None,
                feedback: None,
                auto_review: None,
                rule: None,
            });
        }

        if all_by_rule {
            let source = if used_grant {
                *origin = ApprovalOrigin::RememberedDecision;
                ShellAuthorizationSource::SessionGrant
            } else {
                *origin = ApprovalOrigin::ConfiguredRule;
                ShellAuthorizationSource::ConfiguredRule
            };
            return Ok(bound_to_vision_paths(
                self.decided(call, arguments, source).await,
                vision,
            ));
        }
        if grants.allows_all(tool, policy_targets) {
            *origin = ApprovalOrigin::RememberedDecision;
            return Ok(bound_to_vision_paths(
                self.decided(call, arguments, ShellAuthorizationSource::SessionGrant)
                    .await,
                vision,
            ));
        }
        if self.mode == PermissionMode::Auto && self.creates_a_directory(call, arguments).await {
            return Ok(ordinary_outcome(HumanApprovalProvenance::None));
        }
        if self.sandbox_default == HostSandboxDefault::AllowSandboxed
            && let Some(context) = command.as_ref()
        {
            return Ok(shell_outcome(
                context,
                HumanApprovalProvenance::None,
                ShellAuthorizationSource::JsHost,
            ));
        }

        let ladder = OrdinaryAdmission {
            registry,
            host: self.judgement.command,
            review: self.review,
            mode: self.mode,
            dynamic,
        };
        let reach = if reaches_outside_the_workspace(call.name.as_str()) {
            ReadReach::of(self.scope, policy_targets)
        } else {
            ReadReach::Workspace
        };
        let before_review = match reach {
            ReadReach::Secret => Some(PermissionOutcome::refused(DenialReason::PermissionRequired)),
            ReadReach::Outside => (self.mode != PermissionMode::Auto)
                .then(|| PermissionOutcome::refused(DenialReason::PermissionRequired)),
            ReadReach::Workspace => ladder.settled_before_review(call, arguments).await,
        };
        let settled = match before_review {
            Some(settled) => settled,
            None => self.reviewed(call, arguments, &targets, review_turn, &ladder).await,
        };
        // An `AutoDenied` refusal means the reviewer did not allow the call:
        // nobody could ask it, no answer came back, or its verdict was
        // caution. The call is still unresolved, so a person is asked, and any
        // verdict stays on the outcome.
        let (tool_failure, feedback, auto_review) = match settled {
            PermissionOutcome::Refused {
                denial: DenialReason::PermissionRequired,
                tool_failure,
                feedback,
                auto_review,
                ..
            } => (tool_failure, feedback, auto_review),
            PermissionOutcome::Refused {
                denial: DenialReason::AutoDenied,
                tool_failure,
                feedback,
                auto_review,
                ..
            } => (tool_failure, feedback, auto_review),
            settled => return Ok(bound_to_vision_paths(settled, vision)),
        };
        self.trace_unavailable(
            call,
            if runs_command {
                "command_requires_approval"
            } else {
                "tool_requires_approval"
            },
        );
        Ok(PermissionOutcome::Refused {
            denial: DenialReason::PermissionRequired,
            requirement: Some(PermissionRequirement::ApprovalRequired),
            tool_failure,
            feedback,
            auto_review,
            rule: None,
        })
    }

    /// What the reviewer makes of a call only it is left to settle.
    ///
    /// What it is asked is put together here, from the targets already
    /// resolved, so a call settled sooner never pays for it. A call it cannot
    /// be put to is left unavailable, which asks a person.
    async fn reviewed<'mutation>(
        &self,
        call: &ToolCall,
        arguments: &serde_json::Value,
        targets: &CallTargets,
        review_turn: Option<ReviewTurnContext<'_>>,
        ladder: &OrdinaryAdmission<'_>,
    ) -> PermissionOutcome<'mutation> {
        let Some(review_turn) = self.review.turn_for(review_turn) else {
            return self.review.unavailable(call);
        };
        let subject = ReviewSubject::of(self.judgement, call, arguments).await;
        let request = match &subject {
            Ok(subject) => Some(
                subject
                    .request_with_proven_bindings(call, review_turn, targets, self.judgement.context.host.files())
                    .await,
            ),
            Err(_) => None,
        };
        ladder
            .reviewed(call, arguments, request.as_ref(), &self.judgement.context.cancel)
            .await
    }

    /// What a call that something already settled may then do.
    ///
    /// No rung here admits on a person's authority, so none of them records one.
    async fn decided<'mutation>(
        &self,
        call: &ToolCall,
        arguments: &serde_json::Value,
        source: ShellAuthorizationSource,
    ) -> PermissionOutcome<'mutation> {
        outcome_for_decision(
            self.judgement.registry,
            &call.name,
            arguments,
            self.judgement.command,
            HumanApprovalProvenance::None,
            source,
        )
        .await
    }

    /// The settled command this call would run, when it runs one at all.
    ///
    /// A command that no longer settles is nothing here rather than a failure:
    /// the two rungs that want it, the session's own answer and the host
    /// sandbox, both mean "not this call" when there is no command to name, and
    /// the rung that refuses over it is further down.
    async fn command_context(
        &self,
        call: &ToolCall,
        arguments: &serde_json::Value,
        runs_command: bool,
    ) -> Option<CommandContext> {
        if !runs_command {
            return None;
        }
        run_command_context(self.judgement.registry, &call.name, arguments, self.judgement.command)
            .await
            .ok()
    }

    /// Whether git, run by this command, would also start programs the
    /// repository names, so that no answer remembered from earlier covers it.
    ///
    /// Asked only when there is a remembered answer it could set aside: it
    /// reads the repository's config and hooks.
    async fn runs_repository_programs(&self, command: Option<&CommandContext>) -> bool {
        let Some(command) = command else {
            return false;
        };
        let remembers = !self.grants.is_empty() || self.state.is_some_and(|state| !state.rules().is_empty());
        remembers && command_runs_repository_programs(command, self.judgement.context.host.files()).await
    }

    /// What this session already answered about this exact call.
    fn confirmed(
        &self,
        call: &ToolCall,
        targets: &CallTargets,
        command: Option<&CommandContext>,
    ) -> Option<ConfirmedDecision> {
        let state = self.state?;
        let subject = match command {
            Some(context) => CallSubject::Command(context),
            None => CallSubject::Structured(targets),
        };
        state.decide(&call_rule_key(call, subject).ok()?)
    }

    /// Whether this call only makes a directory, somewhere harmless.
    async fn creates_a_directory(&self, call: &ToolCall, arguments: &serde_json::Value) -> bool {
        let Some(tool) = self.judgement.registry.get(&call.name) else {
            return false;
        };
        creation_may_bypass_auto_review(self.scope, self.judgement.targets.resolver(), tool.as_ref(), arguments).await
    }

    /// What a call whose targets would not resolve is settled as.
    fn resolution_failure<'mutation>(
        &self,
        call: &ToolCall,
        error: CallTargetError,
    ) -> Result<PermissionOutcome<'mutation>, ResolvedAdmissionError> {
        let CallTargetError::Target(target) = &error else {
            return Err(error.into());
        };
        if resolution_refuses_call(&call.name, target) {
            return Ok(PermissionOutcome::refused(DenialReason::PolicyDenied));
        }
        match resolution_failure_message(call, target) {
            Some(message) => Ok(PermissionOutcome::tool_failure(message)),
            None => Err(error.into()),
        }
    }

    /// Records that the call needed somebody and there was nobody.
    fn trace_unavailable(&self, call: &ToolCall, reason: &str) {
        trace_log!(
            self.review.tracer,
            TRACE_SCOPE,
            "event=permission_unavailable mode=headless approval_required=true reason={} tool_name={} call_id={}",
            reason,
            call.name,
            call.id
        );
    }
}
