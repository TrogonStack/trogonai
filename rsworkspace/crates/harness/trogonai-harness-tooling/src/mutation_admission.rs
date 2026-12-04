//! Deciding whether a change to a file may go ahead, and who has to say so.

use trogonai_harness_contracts::mutation::{FileApprovalIntent, MutationInput, PolicyEvaluatedFileTargets};
use trogonai_harness_contracts::{DenyingRule, PermissionMode};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_permissions::session_state::{ConfirmedDecision, SessionPermissions};
use trogonai_harness_permissions::{
    FileTargetPolicy, RuleDecision, authorize_prepared, evaluate_prepared, path_rule_decision,
    structured_file_grant_offer,
};
use trogonai_harness_types::{ToolCall, ToolName};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::mutation::{FileExecutionAuthorization, MutationBinding, SemanticError};
use crate::mutation_call::PreparedFileMutationCall;
use crate::mutation_change::MutationChange;
use crate::mutation_prepare::prepared_mutation;

mod constants;
use constants::{DISCLOSING_TOOL, STALE_PREPARATION, UNREPRESENTABLE_SCOPE};

/// Everything a change to a file is judged against.
#[derive(Debug, Clone, Copy)]
pub struct FileMutationRequest<'a> {
    /// The workspace the change is judged inside.
    pub root: &'a WorkspaceRoot,
    /// How much the session confirms before acting.
    pub mode: PermissionMode,
    /// The rules the user has written down.
    pub rules: &'a PermissionRuleSet,
    /// What the user has already allowed for this session.
    pub session_grants: &'a SessionGrants,
    /// What the user has already allowed for this workspace.
    pub local_grants: &'a SessionGrants,
    /// Whether anyone is there to be asked.
    pub can_prompt: bool,
    /// Answers this session has already confirmed, when it keeps any.
    pub session_state: Option<&'a SessionPermissions>,
    /// Whether the caller wants the preparation itself rather than a decision.
    ///
    /// Set when admission is being run only to build a permission identity, so
    /// every branch that would have asked ends up allowed instead.
    pub prepare_permission_identity: bool,
}

/// How far admission got before it needed the file.
#[derive(Debug)]
pub enum FileMutationAdmission<'c> {
    /// The rules were enough to settle it.
    Decided(FileMutationPreflight<'c>),
    /// The change has to be read off the filesystem before anyone can answer.
    Pending(PendingFileMutation),
}

/// What admission decided about a change to a file.
#[derive(Debug)]
pub enum FileMutationPreflight<'c> {
    /// The write may go ahead.
    Allowed(FileExecutionAuthorization<'c>),
    /// Somebody has to be asked, and this is what they are asked about.
    Prompt(FileExecutionAuthorization<'c>),
    /// Somebody would have to be asked, and nobody is there to ask.
    PermissionRequired(FileExecutionAuthorization<'c>),
    /// A rule says no, and no one is asked to overrule it. Names the stored rule when one refused.
    Denied(Option<DenyingRule>),
}

/// A change the rules could not settle without reading the file.
#[derive(Debug)]
pub struct PendingFileMutation {
    binding: MutationBinding,
    input: MutationInput,
    policy_targets: PolicyEvaluatedFileTargets,
    mutation_prompt_required: bool,
    disclosure_prompt_required: bool,
    retained: Option<trogonai_harness_contracts::RetainedMutation>,
}

/// Settles what the rules alone can settle about a prepared call.
///
/// # Errors
pub fn admit_file_mutation<'c>(
    call: &ToolCall,
    prepared: PreparedFileMutationCall,
    request: &FileMutationRequest<'_>,
) -> Result<FileMutationAdmission<'c>, SemanticError> {
    if !prepared.matches(call, request.root) {
        return Err(SemanticError::new(STALE_PREPARATION));
    }
    let binding = MutationBinding::new(call.id.as_str(), &call.arguments_json);
    let retained = prepared.retained().cloned();
    let (input, targets) = prepared.into_parts();

    let yolo = request.mode == PermissionMode::Yolo;
    let (policy_targets, mutation_prompt_required) = if yolo {
        (authorize_prepared(targets), false)
    } else {
        match evaluate_prepared(
            request.root,
            input.operation(),
            targets,
            request.rules,
            request.session_grants,
            request.local_grants,
        ) {
            FileTargetPolicy::Denied { rule, .. } => {
                return Ok(FileMutationAdmission::Decided(FileMutationPreflight::Denied(rule)));
            }
            FileTargetPolicy::Allowed(targets) => (targets, false),
            FileTargetPolicy::ApprovalRequired(targets) => (targets, true),
        }
    };

    let target_exists = policy_targets
        .items()
        .first()
        .is_some_and(|target| target.expected_identity.is_some());
    let disclosure_prompt_required =
        !yolo && target_exists && disclosure_requires_prompt(request, policy_targets.canonical_target_path());

    let state_may_decide = request.session_state.is_some_and(|state| !state.rules().is_empty());
    if !mutation_prompt_required
        && !disclosure_prompt_required
        && !state_may_decide
        && !request.prepare_permission_identity
    {
        return Ok(FileMutationAdmission::Decided(FileMutationPreflight::Allowed(
            bind_retained(FileExecutionAuthorization::new(input, policy_targets), retained),
        )));
    }
    if !request.can_prompt && mutation_prompt_required && disclosure_prompt_required {
        return Ok(FileMutationAdmission::Decided(
            FileMutationPreflight::PermissionRequired(bind_retained(
                FileExecutionAuthorization::new(input, policy_targets).requiring_read_disclosure(),
                retained,
            )),
        ));
    }

    Ok(FileMutationAdmission::Pending(PendingFileMutation {
        binding,
        input,
        policy_targets,
        mutation_prompt_required,
        disclosure_prompt_required,
        retained,
    }))
}

impl PendingFileMutation {
    /// The decoded call, for a caller that has to read the file it names.
    #[must_use]
    pub const fn input(&self) -> &MutationInput {
        &self.input
    }

    /// The proof the change was authorized against.
    #[must_use]
    pub const fn policy_targets(&self) -> &PolicyEvaluatedFileTargets {
        &self.policy_targets
    }

    /// Finishes the decision against the change that was read.
    ///
    /// # Errors
    ///
    /// Returns [`SemanticError`] when the change cannot be rendered into
    /// something a person could be shown, or when no approval could honestly
    /// describe what it would reach.
    pub fn settle<'c>(
        self,
        change: &'c MutationChange,
        request: &FileMutationRequest<'_>,
    ) -> Result<FileMutationPreflight<'c>, SemanticError> {
        let Self {
            binding,
            input,
            policy_targets,
            mutation_prompt_required,
            disclosure_prompt_required,
            retained: _,
        } = self;
        let prepared = prepared_mutation(change, binding, &input, policy_targets)?;
        let noop = prepared.is_noop();
        let tool = ToolName::new(prepared.tool_name()).expect("a mutation tool's own name");
        let authorization = FileExecutionAuthorization::from_prepared(input, prepared);
        finish(
            authorization,
            noop,
            tool,
            mutation_prompt_required,
            disclosure_prompt_required,
            request,
        )
    }

    /// Settles policy against the preview retained by the host, without rereading it in the guest.
    ///
    /// # Errors
    /// Returns a refusal when an exact approval cannot represent the retained change.
    pub fn settle_retained<'c>(
        self,
        request: &FileMutationRequest<'_>,
    ) -> Result<FileMutationPreflight<'c>, SemanticError> {
        let retained = self.retained.ok_or_else(|| SemanticError::new(STALE_PREPARATION))?;
        let noop = retained.0.before_hash() == Some(retained.0.after_hash());
        let tool = retained.0.call().name.clone();
        let authorization = FileExecutionAuthorization::new(self.input, self.policy_targets).with_retained(retained);
        finish(
            authorization,
            noop,
            tool,
            self.mutation_prompt_required,
            self.disclosure_prompt_required,
            request,
        )
    }
}

fn bind_retained<'c>(
    authorization: FileExecutionAuthorization<'c>,
    retained: Option<trogonai_harness_contracts::RetainedMutation>,
) -> FileExecutionAuthorization<'c> {
    match retained {
        Some(retained) => authorization.with_retained(retained),
        None => authorization,
    }
}

fn finish<'c>(
    mut authorization: FileExecutionAuthorization<'c>,
    noop: bool,
    tool: ToolName,
    mutation_prompt_required: bool,
    disclosure_prompt_required: bool,
    request: &FileMutationRequest<'_>,
) -> Result<FileMutationPreflight<'c>, SemanticError> {
    if disclosure_prompt_required {
        authorization = authorization.requiring_read_disclosure();
    }

    if let Some(state) = request.session_state {
        let already = crate::permission_identity::authorization_file_mutation_rule_key(&authorization)
            .ok()
            .flatten()
            .and_then(|key| state.decide(&key));
        match already {
            Some(ConfirmedDecision::Deny) => return Ok(FileMutationPreflight::Denied(None)),
            Some(ConfirmedDecision::Allow) => {
                return Ok(FileMutationPreflight::Allowed(authorization));
            }
            None => {}
        }
    }

    let prompt_required = if noop {
        disclosure_prompt_required
    } else {
        mutation_prompt_required
    };
    if !prompt_required || request.prepare_permission_identity {
        return Ok(FileMutationPreflight::Allowed(authorization));
    }

    authorization = authorization.with_approval_intent(if noop {
        FileApprovalIntent::EqualityDisclosure
    } else {
        FileApprovalIntent::Mutation
    });
    if !request.can_prompt {
        return Ok(FileMutationPreflight::PermissionRequired(authorization));
    }

    let offer = structured_file_grant_offer(Some(request.root.as_path()), &tool, authorization.policy_targets())
        .map_err(|_| SemanticError::new(UNREPRESENTABLE_SCOPE))?;
    Ok(FileMutationPreflight::Prompt(authorization.with_grant_offer(offer)))
}

/// Whether saying the file already matches is itself something to ask about.
///
/// A write that changes nothing still tells the model what the file holds, so
/// the question is the one the rules answer about reading it.
fn disclosure_requires_prompt(request: &FileMutationRequest<'_>, target_path: &str) -> bool {
    let tool = ToolName::new(DISCLOSING_TOOL).expect("a static tool name");
    match path_rule_decision(request.rules, request.root, &tool, target_path) {
        RuleDecision::Allow | RuleDecision::None => false,
        RuleDecision::Deny => true,
        RuleDecision::Ask => {
            !request.session_grants.allows(&tool, target_path) && !request.local_grants.allows(&tool, target_path)
        }
    }
}
