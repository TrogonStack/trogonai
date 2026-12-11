//! The gate that admits a call.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    DenialReason, FileMutationTool, PermissionDecision, PermissionGate, PermissionMode, RuleDecision,
    ToolAdvertisement, ToolContext, ToolSpec,
};

use trogonai_harness_contracts::permission::ResolvedReadDecision as Read;
use trogonai_harness_workspace::WorkspaceRoot;

use crate::credential_path::holds_credentials;
use crate::grant::SessionGrants;
use crate::mutation::{FileTargetPolicy, FileTargetPreparer, evaluate_prepared};
use crate::projection::RuleProjection;
use crate::rule::{PermissionRule, PermissionRuleSet};
use crate::snapshot::PermissionsSnapshot;
use crate::target::{ArgumentTargets, TargetError, TargetResolver};

/// Admits calls according to the user's stored rules and this session's grants.
///
/// Answers both permission questions from one rule set, which is the whole point
/// of putting the projection inside rather than beside it: the tool the model is
/// offered and the call that is admitted are read from the same configuration.
pub struct RuleGate {
    projection: RuleProjection,
    grants: SessionGrants,
    local_grants: SessionGrants,
    resolver: Arc<dyn TargetResolver>,
    mutations: Option<Arc<FileTargetPreparer>>,
    resolved_read_projection: bool,
}

impl RuleGate {
    /// Builds a gate over these rules.
    #[must_use]
    pub fn new(rules: PermissionRuleSet) -> Self {
        Self {
            projection: RuleProjection::new(rules),
            grants: SessionGrants::new(),
            local_grants: SessionGrants::new(),
            resolver: Arc::new(ArgumentTargets),
            mutations: None,
            resolved_read_projection: false,
        }
    }

    /// Uses the native admission path's workspace-relative rule spelling.
    #[must_use]
    pub const fn with_resolved_read_projection(mut self) -> Self {
        self.resolved_read_projection = true;
        self
    }

    /// Adds the approvals already given this session.
    #[must_use]
    pub fn with_grants(mut self, grants: SessionGrants) -> Self {
        self.grants = grants;
        self
    }

    /// Adds the approvals stored for this workspace rather than this session.
    ///
    /// Kept apart from [`RuleGate::with_grants`] because
    /// `evaluatePreparedFileMutationTargetsInScope` consults the two separately:
    /// one dies with the process and the other outlives it, and a gate that
    /// merged them could not tell a caller which of the two answered.
    #[must_use]
    pub fn with_local_grants(mut self, grants: SessionGrants) -> Self {
        self.local_grants = grants;
        self
    }

    /// Teaches the gate to judge `write_file` and `edit_file`.
    ///
    /// Without this a mutation is refused, because the only other way to judge
    /// one is to reduce it to a path string, and the whole point of the typed
    /// contract is that a path string is not what the write is aimed at. The
    /// preparer is supplied rather than built here for the same reason the
    /// resolver is: reaching a filesystem is the embedder's decision.
    #[must_use]
    pub fn with_mutations(mut self, preparer: FileTargetPreparer) -> Self {
        self.mutations = Some(Arc::new(preparer));
        self
    }

    /// Replaces how calls are reduced to targets.
    ///
    /// The default reduces only what the arguments already contain. A resolver
    /// that can canonicalize workspace paths is what makes file tools judgeable.
    #[must_use]
    pub fn with_resolver(mut self, resolver: Arc<dyn TargetResolver>) -> Self {
        self.resolver = resolver;
        self
    }

    /// The rules being enforced.
    #[must_use]
    pub fn rules(&self) -> &PermissionRuleSet {
        self.projection.rules()
    }

    /// The approvals given this session.
    #[must_use]
    pub fn grants(&self) -> &SessionGrants {
        &self.grants
    }

    /// What this gate currently says, ready to be shown to whoever asked.
    ///
    /// The mode arrives as an argument because the gate does not hold one: a rule set outlives
    /// any single mode the session is run in, and a gate that cached the mode would describe a
    /// session that had since changed it.
    ///
    /// The workspace-local grants are deliberately left out, matching the
    /// reference, which shows `self.grants` only. They are not session state, and
    /// a status line that mixed them in would report approvals the user gave in
    /// an earlier session as ones they gave in this one.
    #[must_use]
    pub fn snapshot<'a>(&'a self, root: &'a WorkspaceRoot, mode: PermissionMode) -> PermissionsSnapshot<'a> {
        PermissionsSnapshot::new(root, mode, &self.grants, self.rules())
    }

    fn resolved_path_decision(&self, spec: &ToolSpec, path: &str, context: &ToolContext) -> RuleDecision {
        self.resolved_path_match(spec, path, context).0
    }

    /// What the rules say about `path`, with the rule that said it.
    ///
    /// A path read with no workspace to resolve it against is refused with no
    /// rule to name, because no rule was consulted.
    fn resolved_path_match(
        &self,
        spec: &ToolSpec,
        path: &str,
        context: &ToolContext,
    ) -> (RuleDecision, Option<&PermissionRule>) {
        let kind = crate::target::TargetKind::from(spec.permission_target);
        let rule = if self.resolved_read_projection && kind.is_path() {
            let Some(root) = context.primary_root().and_then(|path| WorkspaceRoot::new(path).ok()) else {
                return (RuleDecision::Deny, None);
            };
            crate::rule_match::rule_for(
                self.rules(),
                &root,
                &spec.name,
                &crate::target::CallTarget::new(path),
                kind,
            )
        } else {
            self.rules().rule_for_tool(&spec.name, path)
        };
        (rule.map_or(RuleDecision::None, PermissionRule::decision), rule)
    }

    /// What happens when no rule and no grant speaks.
    ///
    /// Mirrors `fallbackDecision`: a read-only call runs, and anything else is
    /// refused as needing permission rather than being asked about, because with
    /// no rule to consult there is nothing for an answer to be recorded against.
    /// Judges a call to a tool that declares a file mutation through the typed contract.
    ///
    /// The change is decoded by the tool's own declaration, so a host tool that
    /// declares an edit under another name is judged exactly like `edit_file`.
    ///
    /// A write is not judged by the path the model typed but by what reaching that path would
    /// touch, so the proof is built first and the rules are read against the directories the
    /// walk actually found.
    ///
    /// The rest of that function lands with the file-mutation preflight unit:
    /// the read-equality disclosure, the session permission state, the semantic
    /// preparation of the edit itself, and the no-op detection that decides
    /// which of the two prompts a settled call still owes.
    async fn decide_mutation(
        &self,
        preparer: &FileTargetPreparer,
        spec: &ToolSpec,
        mutation: &dyn FileMutationTool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        let refuse = |reason: String| PermissionDecision::Deny {
            reason,
            denial: DenialReason::PermissionRequired,
            rule: None,
        };

        let input = match mutation.mutation_input(arguments) {
            Ok(input) => input,
            Err(error) => return refuse(error.to_string()),
        };
        let root = match context.primary_root() {
            Some(path) => match WorkspaceRoot::new(path) {
                Ok(root) => root,
                Err(error) => return refuse(error.to_string()),
            },
            None => return refuse(TargetError::NoWorkspace(spec.name.clone()).to_string()),
        };
        let prepared = match preparer.prepare(&root, &input).await {
            Ok(prepared) => prepared,
            Err(failure) => {
                return refuse(format!("file mutation target resolution failed: {failure}"));
            }
        };

        if context.mode == PermissionMode::Yolo {
            // `authorize_prepared` is what turns the proof into the authority a
            // write executes against. The gate answers with a decision and
            // nothing else, so the proof it would carry is built by the caller
            // that needs it; what matters here is that the walk already ran.
            return PermissionDecision::allow("allowed by yolo mode");
        }

        // Read off before the proof is consumed, so a refusal can name the
        // directory that earned it rather than its index.
        let paths: Vec<String> = prepared
            .items()
            .iter()
            .map(|item| prepared.permission_path(item).to_owned())
            .collect();

        match evaluate_prepared(
            &root,
            input.operation(),
            prepared,
            self.rules(),
            &self.grants,
            &self.local_grants,
        ) {
            FileTargetPolicy::Denied { target_index, rule } => PermissionDecision::denied_by_rule(
                format!("a permission rule denies {} on {}", spec.name, paths[target_index]),
                rule,
            ),
            FileTargetPolicy::Allowed(targets) => PermissionDecision::allow(format!(
                "{} on {} is already permitted",
                spec.name,
                targets.canonical_target_path()
            )),
            // Every target the write would touch is offered as one approval by
            // `structured_file_grant_offer`, which needs a prompt able to carry
            // a scope sentence alongside the grants. Until that prompt exists no
            // grant is suggested, which asks the narrow way rather than offering
            // a reach nobody was shown.
            FileTargetPolicy::ApprovalRequired(targets) => PermissionDecision::Ask {
                reason: format!("{} on {} needs approval", spec.name, targets.canonical_target_path()),
                suggested_grants: Vec::new(),
            },
        }
    }

    /// The answer once no rule and no grant settled the call.
    ///
    /// A `Reversible`-risk tool that says it needs no approval, such as `skill` or `subagent`,
    /// is meant to run unattended even with nothing configured; conflating the two meant this
    /// fallback denied both unconditionally, in every mode but `Yolo`, with no way to admit
    /// them short of a rule or grant production never ships.
    fn fallback(spec: &ToolSpec, requires_approval: bool) -> PermissionDecision {
        if !requires_approval {
            return PermissionDecision::allow("no approval required for this tool");
        }
        PermissionDecision::Deny {
            reason: format!("{} is not read-only and no rule permits it", spec.name),
            denial: DenialReason::PermissionRequired,
            rule: None,
        }
    }
}

impl ToolAdvertisement for RuleGate {
    fn advertises(&self, spec: &ToolSpec, mode: PermissionMode) -> bool {
        self.projection.advertises(spec, mode)
    }

    /// Forwarded rather than left to the default, which would answer the easier
    /// question and offer a provider-executed tool a rule asked the runtime to stop.
    fn advertises_provider_executed(&self, spec: &ToolSpec, mode: PermissionMode) -> bool {
        self.projection.advertises_provider_executed(spec, mode)
    }
}

#[async_trait]
impl PermissionGate for RuleGate {
    fn resolved_read(
        &self,
        spec: &ToolSpec,
        target: &trogonai_harness_contracts::permission::ResolvedReadTarget,
        context: &ToolContext,
    ) -> trogonai_harness_contracts::permission::ResolvedReadDecision {
        let Some(path) = target.canonical_path.to_str() else {
            return Read::Deny;
        };
        if context.mode == PermissionMode::Yolo {
            return Read::Allow;
        }
        let decision = self.resolved_path_decision(spec, path, context);
        if decision == RuleDecision::Deny {
            return Read::Deny;
        }
        if decision == RuleDecision::Allow
            || self.grants.allows(&spec.name, path)
            || self.local_grants.allows(&spec.name, path)
        {
            return Read::Allow;
        }
        match decision {
            RuleDecision::Ask => Read::NeedsApproval,
            RuleDecision::None if holds_credentials(std::path::Path::new(path)) => Read::NeedsApproval,
            RuleDecision::None => Read::Unspecified,
            RuleDecision::Deny => Read::Deny,
            RuleDecision::Allow => Read::Allow,
        }
    }

    /// Rules first, then grants, then the mode.
    ///
    /// A rule that denies is final: `decideFileTargetPolicy` records the denial
    /// before it looks at grants at all, so a session approval cannot reopen
    /// something configuration closed. A grant only silences a prompt.
    ///
    /// Every target the call names is judged, not just the first. A rename has a
    /// source and a destination, and a rule or a grant covering the file being
    /// moved says nothing about where it is being moved to. One denial refuses
    /// the call; approval takes all of them.
    async fn evaluate(
        &self,
        spec: &ToolSpec,
        requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        if context.mode == PermissionMode::Yolo {
            return PermissionDecision::allow("allowed by yolo mode");
        }

        let targets = match self.resolver.resolve_all(spec, arguments, context).await {
            Ok(targets) => targets,
            Err(error) => {
                return PermissionDecision::Deny {
                    reason: error.to_string(),
                    denial: DenialReason::PermissionRequired,
                    rule: None,
                };
            }
        };

        let mut needs_asking = None;
        let mut authorized_by_rule = true;
        for entry in targets.iter() {
            let target = entry.target.as_str();
            let (decision, rule) = self.resolved_path_match(spec, target, context);
            match decision {
                RuleDecision::Deny => {
                    return PermissionDecision::denied_by_rule(
                        format!("a permission rule denies {} on {target}", spec.name),
                        rule.map(PermissionRule::denying),
                    );
                }
                RuleDecision::Allow => {}
                // A grant answers an `ask` rule for the target it names, and only
                // for that one. Another target still has to earn its own answer.
                RuleDecision::Ask if self.grants.allows(&spec.name, target) => {}
                RuleDecision::Ask => needs_asking = needs_asking.or(Some(target.to_owned())),
                RuleDecision::None => authorized_by_rule = false,
            }
        }

        if let Some(target) = needs_asking {
            return PermissionDecision::Ask {
                reason: format!("{} on {target} needs approval", spec.name),
                suggested_grants: Vec::new(),
            };
        }
        if authorized_by_rule {
            return PermissionDecision::allow(format!(
                "a permission rule allows {} on {}",
                spec.name,
                targets.primary().target
            ));
        }
        if targets
            .iter()
            .all(|entry| self.grants.allows(&spec.name, entry.target.as_str()))
        {
            return PermissionDecision::allow(format!(
                "approved earlier this session for {}",
                targets.primary().target
            ));
        }
        Self::fallback(spec, requires_approval)
    }

    /// Judges the change the tool's declaration decodes, never the arguments as
    /// a path.
    ///
    /// Without a preparer there is no proof to judge the change against, so the
    /// call is refused as needing the file-mutation contract, which is what
    /// admits it once that contract has prepared and approved the exact change.
    async fn evaluate_file_mutation(
        &self,
        spec: &ToolSpec,
        mutation: &dyn FileMutationTool,
        _requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        if let Some(preparer) = self.mutations.as_ref() {
            return self.decide_mutation(preparer, spec, mutation, arguments, context).await;
        }
        if context.mode == PermissionMode::Yolo {
            return PermissionDecision::allow("allowed by yolo mode");
        }
        PermissionDecision::Deny {
            reason: TargetError::declared_mutation(&spec.name, arguments).to_string(),
            denial: DenialReason::PermissionRequired,
            rule: None,
        }
    }

    /// Asked again at execution with the same declaration, so the answer at the
    /// point the change runs is read from the same contract as the first.
    async fn evaluate_file_mutation_execution(
        &self,
        spec: &ToolSpec,
        mutation: &dyn FileMutationTool,
        requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        self.evaluate_file_mutation(spec, mutation, requires_approval, arguments, context)
            .await
    }
}

#[cfg(test)]
mod tests;
