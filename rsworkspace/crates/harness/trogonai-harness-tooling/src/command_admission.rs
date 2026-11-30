//! What a permission answer authorizes, in terms execution can check again.
//!
//! Nothing in this module asks anyone anything. It is the vocabulary the asking
//! layer answers in, and the shape execution reads.

use trogonai_harness_contracts::{CommandEnvironment, DenialReason, DenyingRule, MutationApprover};

/// How a command is executed once admitted.
///
/// A TTY run and a captured run share a command line but not a permission identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommandExecutionMode {
    /// Output is captured and returned to the model.
    #[default]
    Captured,
    /// The command runs in an interactive terminal session.
    Tty,
}
use trogonai_harness_permissions::classification::{Decision, Verdict};
use trogonai_harness_permissions::command_effect::{self, ApprovalReason, TargetOs};
use trogonai_harness_types::FileIdentity;

use crate::mutation::FileExecutionAuthorization;
use crate::shell_snapshot::StartupApproval;

/// Everything about a shell request that a permission answer is given for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandContext {
    /// The command line as written.
    pub command: String,
    /// The working directory the command was resolved against.
    pub resolved_cwd: String,
    /// Whether the command was asked to run detached.
    pub background: bool,
    /// The operating system the plan is built for.
    pub target_os: TargetOs,
    /// What the command starts up inside.
    pub environment: CommandEnvironment,
    /// Whether the command is captured or runs in a TTY session.
    pub execution_mode: CommandExecutionMode,
    /// The startup files the approval was given under.
    pub startup: StartupApproval,
}

impl CommandContext {
    /// A request in the default environment.
    #[must_use]
    pub fn new(
        command: impl Into<String>,
        resolved_cwd: impl Into<String>,
        background: bool,
        target_os: TargetOs,
    ) -> Self {
        Self {
            command: command.into(),
            resolved_cwd: resolved_cwd.into(),
            background,
            target_os,
            environment: CommandEnvironment::Legacy,
            execution_mode: CommandExecutionMode::Captured,
            startup: StartupApproval::Unbound,
        }
    }

    /// The same request, starting up inside a named environment.
    #[must_use]
    pub fn with_environment(mut self, environment: CommandEnvironment) -> Self {
        self.environment = environment;
        self
    }
}

/// The request a permission answer was actually given for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionFingerprint(CommandContext);

impl AdmissionFingerprint {
    /// Captures what was decided about.
    #[must_use]
    pub fn new(context: &CommandContext) -> Self {
        Self(context.clone())
    }

    /// Whether `context` is the same request this authority was given for.
    #[must_use]
    pub fn matches(&self, context: &CommandContext) -> bool {
        self.0 == *context
    }

    /// The captured request.
    #[must_use]
    pub const fn context(&self) -> &CommandContext {
        &self.0
    }
}

/// Where the permission to route a command through a shell came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellAuthorizationSource {
    /// A rule the user configured before the session.
    ConfiguredRule,
    /// State carried by this session's permission engine.
    SessionState,
    /// A grant the user made earlier in this session.
    SessionGrant,
    /// The user allowed this one call.
    InteractiveOnce,
    /// The user allowed this call and every later one like it.
    InteractiveAlways,
    /// The session runs unattended in automatic mode.
    AutoMode,
    /// An automatic reviewer allowed it.
    AutoClassifier,
    /// Permissions are disabled outright.
    Yolo,
    /// The JavaScript host vouches for the call itself.
    JsHost,
}

impl ShellAuthorizationSource {
    /// The name this source is written as in a trace line.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ConfiguredRule => "configured_rule",
            Self::SessionState => "session_state",
            Self::SessionGrant => "session_grant",
            Self::InteractiveOnce => "interactive_once",
            Self::InteractiveAlways => "interactive_always",
            Self::AutoMode => "auto_mode",
            Self::AutoClassifier => "auto_classifier",
            Self::Yolo => "yolo",
            Self::JsHost => "js_host",
        }
    }
}

/// How far a shell request was authorized, and for exactly which request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandExecutionAuthority {
    /// Only the planned direct pipeline may run, never a shell.
    DirectOnly(AdmissionFingerprint),
    /// A shell may carry the command, on this authority.
    ShellAllowed {
        /// The request the authority was given for.
        fingerprint: AdmissionFingerprint,
        /// Where the authority came from.
        source: ShellAuthorizationSource,
    },
}

/// One file a vision call was authorized to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisionPathExecutionTarget {
    /// The path as resolved when permission was decided.
    pub canonical_path: String,
    /// What the host reported at that path, so a swap is caught at read time.
    pub identity: FileIdentity,
}

/// Every file a vision call was authorized to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisionPathExecutionAuthority {
    /// The authorized targets, in the order they were requested.
    pub targets: Vec<VisionPathExecutionTarget>,
}

/// What an admitted call is allowed to do.
#[derive(Debug)]
pub enum ToolExecutionAuthority<'mutation> {
    /// Nothing needs re-checking; the call is what it says it is.
    Ordinary,
    /// An immutable search root captured before interactive approval.
    ScopedRead(crate::read_access::ReadExecutionAuthority),
    /// A shell request, with the authority it was admitted under.
    RunCommand(CommandExecutionAuthority),
    /// A file mutation, with the proof its targets were evaluated from.
    FileMutation(Box<FileExecutionAuthorization<'mutation>>),
    /// A vision call, with the files it may read.
    VisionPaths(VisionPathExecutionAuthority),
}

impl ToolExecutionAuthority<'_> {
    /// Whether a dispatcher may carry this admission on its own, by admitting
    /// exactly `call`, rather than judging the call again.
    ///
    /// A file mutation qualifies only when its authorization was settled for
    /// this very call: the tool registered under the call's name reads the
    /// same change out of the arguments, a workspace-anchored change is
    /// anchored at `primary_root`, and any prepared change is bound to this
    /// call's id and argument bytes. Judging it again would fail for the
    /// wrong reason: the rule gate refuses `write_file` and `edit_file` by
    /// name, because they are authorized through the mutation contract and not
    /// by target, so an already-authorized change would be refused as needing
    /// approval. A vision call is never admitted this way.
    #[must_use]
    pub fn admits_exact_call(
        &self,
        registry: &crate::Registry,
        primary_root: Option<&std::path::Path>,
        call: &trogonai_harness_types::ToolCall,
    ) -> bool {
        match self {
            Self::Ordinary | Self::ScopedRead(_) | Self::RunCommand(_) => true,
            Self::FileMutation(authorization) => {
                let Ok(arguments) = serde_json::from_str::<serde_json::Value>(&call.arguments_json) else {
                    return false;
                };
                let input_matches = registry
                    .get(&call.name)
                    .and_then(|tool| tool.file_mutation())
                    .is_some_and(|tool| {
                        tool.mutation_input(&arguments)
                            .is_ok_and(|input| &input == authorization.input())
                    });
                let targets = authorization.policy_targets();
                let workspace_matches = targets.anchor().scope
                    != trogonai_harness_contracts::mutation::TraversalScope::Workspace
                    || primary_root == Some(std::path::Path::new(targets.anchor_path()));
                input_matches
                    && workspace_matches
                    && authorization.prepared().is_none_or(|prepared| {
                        prepared.operation() == authorization.input().operation()
                            && prepared.binding().matches(call.id.as_str(), &call.arguments_json)
                    })
            }
            Self::VisionPaths(_) => false,
        }
    }
}

/// Whether a person answered, and how durably.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum HumanApprovalProvenance {
    /// Nobody was asked.
    #[default]
    None,
    /// A person allowed this one call.
    Once,
    /// A person allowed this call and every later one like it.
    Always,
}

impl HumanApprovalProvenance {
    /// Who approved an admitted file change, in the terms the host that commits
    /// it is told.
    ///
    /// A person's answer wins over a verdict that came with it: when the reviewer
    /// left the change for a person, the person is who approved it. A clear verdict
    /// with no person is the reviewer's approval. Anything else was admitted by a
    /// rule, a grant or the mode, without anyone being asked.
    #[must_use]
    pub fn mutation_approver(self, auto_review: Option<Verdict>) -> MutationApprover {
        match (self, auto_review) {
            (Self::Once, _) => MutationApprover::PersonOnce,
            (Self::Always, _) => MutationApprover::PersonAlways,
            (Self::None, Some(verdict)) if verdict.decision == Decision::Clear => MutationApprover::Reviewer {
                risk: verdict.risk,
                rationale: verdict.rationale,
            },
            (Self::None, _) => MutationApprover::Rule,
        }
    }
}

/// What the call is still missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PermissionRequirement {
    /// A configured rule says to ask, and nobody can be asked.
    ConfiguredRule,
    /// An approval is needed and no prompter is available.
    ApprovalRequired,
}

/// What the permission layer decided about one tool call.
///
/// The `decision` field is not lost. Its two admitting values, `once` and `always`, are what
/// [`HumanApprovalProvenance`] already records, and its three denying values are what
/// [`DenialReason`] already records.
#[derive(Debug)]
pub enum PermissionOutcome<'mutation> {
    /// The call runs.
    Admitted {
        /// What it is allowed to do.
        authority: ToolExecutionAuthority<'mutation>,
        /// Whether a person said so, and how durably.
        human_approval: HumanApprovalProvenance,
        /// Anything the person typed alongside their answer.
        feedback: Option<String>,
        /// The automatic review that allowed it, when one did.
        auto_review: Option<Verdict>,
    },
    /// The call does not run.
    Refused {
        /// Which kind of refusal this is.
        denial: DenialReason,
        /// What the call would need to stop being refused.
        requirement: Option<PermissionRequirement>,
        /// A message for the model, when the refusal is the tool's own failure.
        tool_failure: Option<String>,
        /// Anything the person typed alongside their answer.
        feedback: Option<String>,
        /// The automatic review that refused it, when one did.
        auto_review: Option<Verdict>,
        /// The stored rule that refused it, when one did.
        rule: Option<DenyingRule>,
    },
}

impl<'mutation> PermissionOutcome<'mutation> {
    /// An admitted call nobody was asked about.
    #[must_use]
    pub const fn admitted(authority: ToolExecutionAuthority<'mutation>) -> Self {
        Self::Admitted {
            authority,
            human_approval: HumanApprovalProvenance::None,
            feedback: None,
            auto_review: None,
        }
    }

    /// A refusal of the given kind, with nothing else to say about it.
    #[must_use]
    pub const fn refused(denial: DenialReason) -> Self {
        Self::Refused {
            denial,
            requirement: None,
            tool_failure: None,
            feedback: None,
            auto_review: None,
            rule: None,
        }
    }

    /// A policy refusal, naming the stored rule that made it when one did.
    #[must_use]
    pub const fn refused_by_rule(rule: Option<DenyingRule>) -> Self {
        Self::Refused {
            denial: DenialReason::PolicyDenied,
            requirement: None,
            tool_failure: None,
            feedback: None,
            auto_review: None,
            rule,
        }
    }

    /// Builds a policy-denied tool failure so incomplete outcomes cannot grant authority.
    #[must_use]
    pub fn tool_failure(message: impl Into<String>) -> Self {
        Self::Refused {
            denial: DenialReason::PolicyDenied,
            requirement: None,
            tool_failure: Some(message.into()),
            feedback: None,
            auto_review: None,
            rule: None,
        }
    }

    /// Whether the call was refused.
    #[must_use]
    pub const fn is_denied(&self) -> bool {
        matches!(self, Self::Refused { .. })
    }

    /// What the call may do, when it may do anything.
    #[must_use]
    pub const fn execution_authority(&self) -> Option<&ToolExecutionAuthority<'mutation>> {
        match self {
            Self::Admitted { authority, .. } => Some(authority),
            Self::Refused { .. } => None,
        }
    }

    /// Which kind of refusal this is, when it is one.
    #[must_use]
    pub const fn denial_reason(&self) -> Option<DenialReason> {
        match self {
            Self::Refused { denial, .. } => Some(*denial),
            Self::Admitted { .. } => None,
        }
    }

    /// Whether a person answered, and how durably.
    #[must_use]
    pub const fn human_approval(&self) -> HumanApprovalProvenance {
        match self {
            Self::Admitted { human_approval, .. } => *human_approval,
            Self::Refused { .. } => HumanApprovalProvenance::None,
        }
    }

    /// Anything the person typed alongside their answer.
    #[must_use]
    pub fn feedback(&self) -> Option<&str> {
        let (Self::Admitted { feedback, .. } | Self::Refused { feedback, .. }) = self;
        feedback.as_deref()
    }

    /// The same outcome, carrying anything the person typed alongside their
    /// answer.
    ///
    /// A note is context for whoever reads the outcome next, never part of the
    /// decision, so it is attached after the decision is made and attaches to
    /// either state.
    #[must_use]
    pub fn with_feedback(mut self, note: Option<String>) -> Self {
        let (Self::Admitted { feedback, .. } | Self::Refused { feedback, .. }) = &mut self;
        *feedback = note;
        self
    }

    /// The same outcome, carrying the automatic review that led to it.
    ///
    /// A verdict explains why the outcome is what it is rather than being part
    /// of the decision, which is why a rung that reaches a person about a call a
    /// reviewer already looked at puts the same verdict back on the answer.
    #[must_use]
    pub fn with_auto_review(mut self, verdict: Option<Verdict>) -> Self {
        let (Self::Admitted { auto_review, .. } | Self::Refused { auto_review, .. }) = &mut self;
        *auto_review = verdict;
        self
    }

    /// The automatic review behind this outcome, when one produced it.
    #[must_use]
    pub const fn auto_review(&self) -> Option<&Verdict> {
        let (Self::Admitted { auto_review, .. } | Self::Refused { auto_review, .. }) = self;
        auto_review.as_ref()
    }
}

/// What a command is entitled to before anybody is asked about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultApproval {
    /// It may run as the planned direct pipeline, and no other way.
    DirectOnly(AdmissionFingerprint),
    /// It cannot run until somebody approves it, for this reason.
    ApprovalRequired(ApprovalReason),
}

/// What `context` may do with no approval behind it.
///
/// An explicit shell is never direct, whatever the command says, because the
/// shell is free to do something else with it.
#[must_use]
pub fn default_for_run_command(context: &CommandContext) -> DefaultApproval {
    if context.environment.requires_shell_route() {
        return DefaultApproval::ApprovalRequired(ApprovalReason::DynamicShell);
    }
    match command_effect::plan(
        &context.command,
        &context.resolved_cwd,
        context.background,
        context.target_os,
    ) {
        command_effect::Admission::DirectReadOnly(_) => DefaultApproval::DirectOnly(AdmissionFingerprint::new(context)),
        command_effect::Admission::ApprovalRequired(reason) => DefaultApproval::ApprovalRequired(reason),
    }
}

#[cfg(test)]
mod tests;
