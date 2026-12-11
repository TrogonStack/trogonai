//! The permission contract.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::pattern::GlobPattern;
pub use crate::permission_mode::PermissionMode;
pub use crate::permission_name::{PermissionName, PermissionSubject};
pub use crate::rule_decision::RuleDecision;
use crate::tool::FileMutationTool;
use crate::tool_spec::{ToolContext, ToolSpec};

/// The bare allow/ask/deny axis, used by stored rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionAction {
    /// Permit without asking.
    Allow,
    /// Ask the user.
    Ask,
    /// Refuse.
    Deny,
}

impl PermissionAction {
    /// The word a stored rule is written and displayed with.
    ///
    /// Naming the three words once keeps the status line, the JSON, and the config file
    /// spelling them the same way, which is what makes a rule a person read somewhere something
    /// they can type back.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    /// Every action a rule may take.
    pub const ALL: [Self; 3] = [Self::Allow, Self::Ask, Self::Deny];

    /// The action this word names, if it names one.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|action| raw.eq_ignore_ascii_case(action.label()))
    }
}

impl std::fmt::Display for PermissionAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Why a call was refused.
///
/// Mirrors `ToolPermissionDenialReason`. The distinction matters to the model:
/// `UserDenied` is feedback it should adapt to, while `PermissionRequired` means
/// the action is still available if it asks properly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenialReason {
    /// The user declined.
    UserDenied,
    /// A classifier declined without asking.
    AutoDenied,
    /// A stored rule forbids it.
    PolicyDenied,
    /// The action needs a grant that does not exist yet.
    PermissionRequired,
}

impl DenialReason {
    /// The name a trace line records this reason under.
    ///
    /// Spelled out here rather than derived, so a variant renamed in Rust cannot silently
    /// rename a line somebody greps for.
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::UserDenied => "user_denied",
            Self::AutoDenied => "auto_denied",
            Self::PolicyDenied => "policy_denied",
            Self::PermissionRequired => "permission_required",
        }
    }
}

/// One "allow this for the rest of the session" answer.
///
/// Legacy grants match targets as patterns. Exact approvals retain literal target semantics
/// when a filename contains pattern metacharacters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGrant {
    /// Permission category or tool name this covers, as a pattern.
    pub permission: GlobPattern,
    /// Targets within it that were approved.
    pub pattern: GlobPattern,
    /// How the target is matched. Omitted legacy values retain pattern matching.
    #[serde(default, skip_serializing_if = "SessionGrantTargetMatching::is_pattern")]
    pub target_matching: SessionGrantTargetMatching,
}

/// Whether a grant target is an intentional pattern or literal text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionGrantTargetMatching {
    /// Use the existing permission glob dialect.
    #[default]
    Pattern,
    /// Match the target byte for byte, including metacharacters.
    Literal,
}

impl SessionGrantTargetMatching {
    /// Whether this is the legacy representation omitted from stored grants.
    #[must_use]
    pub const fn is_pattern(&self) -> bool {
        matches!(self, Self::Pattern)
    }
}

impl SessionGrant {
    /// Builds an intentional pattern grant, preserving the legacy dialect.
    #[must_use]
    pub fn new(permission: impl Into<GlobPattern>, pattern: impl Into<GlobPattern>) -> Self {
        Self {
            permission: permission.into(),
            pattern: pattern.into(),
            target_matching: SessionGrantTargetMatching::Pattern,
        }
    }

    /// Builds authority for one target without interpreting its metacharacters.
    /// Targets without metacharacters retain their equivalent legacy encoding.
    #[must_use]
    pub fn exact(permission: impl Into<GlobPattern>, target: impl Into<GlobPattern>) -> Self {
        let mut grant = Self::new(permission, target);
        if grant.pattern.as_str().contains(['*', '?']) {
            grant.target_matching = SessionGrantTargetMatching::Literal;
        }
        grant
    }
}

/// The stored rule that refused a call, spelled the way its author wrote it.
///
/// The model is told which rule matched and what its author said to do instead,
/// because a refusal that only names its kind leaves the model guessing which
/// part of the call to change, and the usual guess is to try it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DenyingRule {
    rule: String,
    fix: Option<String>,
}

impl DenyingRule {
    /// The rule written as `permission: pattern`, with what to do instead when its author said.
    #[must_use]
    pub fn new(permission: &str, pattern: &str, fix: Option<&str>) -> Self {
        Self {
            rule: format!("{permission}: {pattern}"),
            fix: fix.map(str::to_owned),
        }
    }

    /// The rule as `permission: pattern`.
    #[must_use]
    pub fn rule(&self) -> &str {
        &self.rule
    }

    /// What the rule's author said to do instead, when they said.
    #[must_use]
    pub fn fix(&self) -> Option<&str> {
        self.fix.as_deref()
    }
}

/// What the gate decided about one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    /// Run it.
    Allow {
        /// Human-readable justification, surfaced in traces.
        reason: String,
    },
    /// Ask the user first, offering these grants as the remember-this options.
    Ask {
        /// What the user is being asked to permit.
        reason: String,
        /// Rules that would pre-approve this call in future.
        suggested_grants: Vec<SessionGrant>,
    },
    /// Refuse.
    Deny {
        /// Why, phrased for the model to read.
        reason: String,
        /// Which kind of refusal this is.
        denial: DenialReason,
        /// The stored rule that refused it, when one did.
        rule: Option<DenyingRule>,
    },
}

impl PermissionDecision {
    /// An allow with a fixed justification.
    #[must_use]
    pub fn allow(reason: impl Into<String>) -> Self {
        Self::Allow { reason: reason.into() }
    }

    /// A policy denial.
    #[must_use]
    pub fn policy_denied(reason: impl Into<String>) -> Self {
        Self::denied_by_rule(reason, None)
    }

    /// A policy denial, naming the stored rule that made it when one did.
    #[must_use]
    pub fn denied_by_rule(reason: impl Into<String>, rule: Option<DenyingRule>) -> Self {
        Self::Deny {
            reason: reason.into(),
            denial: DenialReason::PolicyDenied,
            rule,
        }
    }

    /// The justification, whichever arm this is.
    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Self::Allow { reason } | Self::Ask { reason, .. } | Self::Deny { reason, .. } => reason,
        }
    }

    /// Whether the call may proceed without further interaction.
    #[must_use]
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow { .. })
    }
}

/// Decides which tools are worth offering to the model at all.
///
/// Separate from admission because the registry needs only this half, and making
/// it a supertrait of [`PermissionGate`] is what stops the two halves drifting: a
/// policy cannot answer "may this run" without also answering "should the model
/// ever see it". Advertising a tool whose every call is refused wastes a turn to
/// discover; hiding one the rules would have allowed silently removes an ability.
pub trait ToolAdvertisement: Send + Sync {
    /// Whether `spec` belongs in the advertised list under `mode`.
    fn advertises(&self, spec: &ToolSpec, mode: PermissionMode) -> bool {
        let _ = (spec, mode);
        true
    }

    /// Whether a tool the provider runs itself belongs in the advertised list.
    ///
    /// Stricter than [`ToolAdvertisement::advertises`], for a reason worth stating: an
    /// unsettled `ask` normally leaves a tool advertised, because the prompt is where the
    /// person gets to decide. A provider-executed call never reaches a prompt, so leaving it
    /// advertised offers something that can only run without the permission it was told to ask
    /// for. Here `ask` hides it, exactly like `deny`.
    ///
    /// Defaults to [`ToolAdvertisement::advertises`], so a policy that does not
    /// draw the distinction treats every tool as locally dispatched, which is
    /// the answer that asks more rather than less.
    fn advertises_provider_executed(&self, spec: &ToolSpec, mode: PermissionMode) -> bool {
        self.advertises(spec, mode)
    }
}

/// Decides whether a tool call may run.
///
/// A trait bound states the same requirement to the compiler directly, and the [`ToolSpec`]
/// fields it needs are ordinary methods.
#[async_trait]
pub trait PermissionGate: ToolAdvertisement {
    /// Judges descriptor-derived evidence without resolving or prompting again.
    /// Unknown gates refuse this capability rather than inheriting call approval.
    fn resolved_read(
        &self,
        spec: &ToolSpec,
        target: &ResolvedReadTarget,
        context: &ToolContext,
    ) -> ResolvedReadDecision {
        let _ = (spec, target, context);
        ResolvedReadDecision::Unsupported
    }

    /// Evaluates one call. `arguments` is the parsed tool input, so the gate can
    /// scope its answer to the actual paths or commands involved.
    ///
    /// `requires_approval` is the calling tool's own
    /// [`Tool::requires_approval`](crate::Tool::requires_approval), carried in
    /// rather than read off `spec`: a gate falling back with no rule or grant to
    /// consult has to answer from the tool's own posture, not from
    /// [`ToolSpec::risk`], which answers a different question (what a call does,
    /// not whose decision running it is).
    async fn evaluate(
        &self,
        spec: &ToolSpec,
        requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision;

    /// Evaluates the same call again, at the point it is about to run.
    ///
    /// Dispatch asks twice because the two questions are not the same one: admission asks
    /// whether this call is permitted at all, and execution asks whether it is still permitted
    /// now that the permission to run it has been settled. A gate whose answer rests on the
    /// state of the filesystem is the reason the second question exists, since what it read to
    /// admit the call can have changed by the time the call runs.
    ///
    /// Defaults to [`PermissionGate::evaluate`], so a gate that does not draw
    /// the distinction simply stands by its first answer.
    async fn evaluate_execution(
        &self,
        spec: &ToolSpec,
        requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        self.evaluate(spec, requires_approval, arguments, context).await
    }

    /// Evaluates a call to a tool that declares itself a change to a file.
    ///
    /// The declaration, not the tool's name, is what makes a call a file mutation: a host tool
    /// takes on the mutation contract by answering [`Tool::file_mutation`](crate::Tool::file_mutation),
    /// so dispatch hands that answer in and the gate decodes the change through it rather than
    /// guessing the shape of the arguments from what the tool is called.
    ///
    /// Defaults to [`PermissionGate::evaluate`], so a gate that does not judge
    /// file mutations apart answers them like any other call.
    async fn evaluate_file_mutation(
        &self,
        spec: &ToolSpec,
        mutation: &dyn FileMutationTool,
        requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        let _ = mutation;
        self.evaluate(spec, requires_approval, arguments, context).await
    }

    /// Evaluates the same file mutation again, at the point it is about to run.
    ///
    /// The second question [`PermissionGate::evaluate_execution`] asks, for a
    /// call that declares itself a change to a file.
    ///
    /// Defaults to [`PermissionGate::evaluate_execution`], for the same reason
    /// [`PermissionGate::evaluate_file_mutation`] defaults to
    /// [`PermissionGate::evaluate`].
    async fn evaluate_file_mutation_execution(
        &self,
        spec: &ToolSpec,
        mutation: &dyn FileMutationTool,
        requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        let _ = mutation;
        self.evaluate_execution(spec, requires_approval, arguments, context)
            .await
    }
}

/// Descriptor-derived identity and canonical location of a held read target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedReadTarget {
    /// Absolute path reported by the held resource.
    pub canonical_path: std::path::PathBuf,
    /// Identity obtained from the same resource.
    pub identity: trogonai_harness_types::FileIdentity,
}

/// The open file or directory a read target was judged through.
#[derive(Clone)]
pub enum HeldReadResource {
    /// A directory held open since it was resolved.
    Directory(std::sync::Arc<dyn trogonai_harness_host::Directory>),
    /// A regular file held open since it was resolved.
    File(std::sync::Arc<dyn trogonai_harness_host::OpenedRegularFile>),
}

impl std::fmt::Debug for HeldReadResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Directory(_) => "Directory",
            Self::File(_) => "File",
        })
    }
}

/// A read target permission policy judged, together with the resource it was
/// judged through.
///
/// Whoever is lent the target reads through `held` rather than opening
/// `target.canonical_path` again. A path can be made to name a different
/// object after the judgement (a file deleted and recreated may even reuse
/// the inode), but a held resource cannot.
#[derive(Clone, Debug)]
pub struct ApprovedReadTarget {
    target: ResolvedReadTarget,
    held: HeldReadResource,
}

impl ApprovedReadTarget {
    /// Pairs `target` with the resource its path and identity were read from.
    #[must_use]
    pub fn new(target: ResolvedReadTarget, held: HeldReadResource) -> Self {
        Self { target, held }
    }

    /// The canonical path and identity policy judged.
    #[must_use]
    pub fn target(&self) -> &ResolvedReadTarget {
        &self.target
    }

    /// The resource the target was judged through.
    #[must_use]
    pub fn held(&self) -> &HeldReadResource {
        &self.held
    }
}

/// Noninteractive judgement of a held target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedReadDecision {
    /// Existing policy independently permits the target.
    Allow,
    /// Configuration explicitly denies the target.
    Deny,
    /// Approval or an inherited admitted subtree is required.
    NeedsApproval,
    /// No configured policy matched the target.
    Unspecified,
    /// This gate cannot judge descriptor-derived targets.
    Unsupported,
}

/// A gate that permits everything, matching [`PermissionMode::Yolo`].
///
/// Kept here rather than in `trogonai-harness-permissions` so test harnesses and embedders that
/// supply their own policy need not depend on the policy crate.
#[derive(Debug, Clone, Copy, Default)]
pub struct AllowAll;

impl ToolAdvertisement for AllowAll {}

#[async_trait]
impl PermissionGate for AllowAll {
    fn resolved_read(&self, _: &ToolSpec, _: &ResolvedReadTarget, _: &ToolContext) -> ResolvedReadDecision {
        ResolvedReadDecision::Allow
    }

    async fn evaluate(
        &self,
        _spec: &ToolSpec,
        _requires_approval: bool,
        _arguments: &serde_json::Value,
        _context: &ToolContext,
    ) -> PermissionDecision {
        PermissionDecision::allow("allowed by yolo mode")
    }
}

impl From<PermissionAction> for RuleDecision {
    fn from(action: PermissionAction) -> Self {
        match action {
            PermissionAction::Allow => Self::Allow,
            PermissionAction::Ask => Self::Ask,
            PermissionAction::Deny => Self::Deny,
        }
    }
}

#[cfg(test)]
mod tests;
