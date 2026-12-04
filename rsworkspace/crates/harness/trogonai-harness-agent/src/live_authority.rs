//! Deciding a child action against the authority read for it.

use std::borrow::Cow;

use trogonai_harness_contracts::DenialReason;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_tooling::command_admission::{HumanApprovalProvenance, PermissionOutcome, ToolExecutionAuthority};
use trogonai_harness_tooling::tool_admission::CallPermissionIdentity;
use trogonai_harness_types::ToolCall;
use trogonai_harness_workspace::WorkspaceRoot;

use crate::runtime_deps::{
    AuthorityUnreadableError, LiveToolAuthorityDecision, LiveToolAuthorityProvider, ResolvedLiveToolAuthority,
};
use crate::tool_admission::append_frozen_file_mutation_grants;
use crate::tool_batch::UnexecutedCall;

impl LiveToolAuthorityDecision {
    /// Whether an action decided this way must not run.
    ///
    /// An authority nobody could read refuses for the same reason an authority
    /// that said no does: there is nothing the action can proceed under.
    #[must_use]
    pub const fn rejects_execution(self) -> bool {
        matches!(self, Self::Deny | Self::Unavailable)
    }
}

impl ResolvedLiveToolAuthority {
    /// Whether the action this authority was read for must not run.
    #[must_use]
    pub const fn rejects_execution(&self) -> bool {
        self.decision.rejects_execution()
    }

    /// Whether nobody could say what the action is allowed to do.
    #[must_use]
    pub const fn is_unavailable(&self) -> bool {
        matches!(self.decision, LiveToolAuthorityDecision::Unavailable)
    }
}

/// The same outcome, refused because the live authority says so.
///
/// What it leaves is what a refusal still needs: what the call would require, the tool's own
/// failure, and the automatic review that looked at it.
#[must_use]
pub fn reject_for_live_authority(outcome: PermissionOutcome<'_>) -> PermissionOutcome<'_> {
    let (requirement, tool_failure, auto_review) = match outcome {
        PermissionOutcome::Admitted { auto_review, .. } => (None, None, auto_review),
        PermissionOutcome::Refused {
            requirement,
            tool_failure,
            auto_review,
            ..
        } => (requirement, tool_failure, auto_review),
    };
    PermissionOutcome::Refused {
        denial: DenialReason::PolicyDenied,
        requirement,
        tool_failure,
        feedback: None,
        auto_review,
        rule: None,
    }
}

/// Why the authority in force refuses an action outright.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveAuthorityRefusal {
    /// The authority said no.
    Denied,
    /// Nobody could say what the action is allowed to do.
    Unavailable,
}

impl LiveAuthorityRefusal {
    /// The refusal an authority hands down, when it hands one down.
    #[must_use]
    pub const fn of(resolved: &ResolvedLiveToolAuthority) -> Option<Self> {
        match resolved.decision {
            LiveToolAuthorityDecision::Deny => Some(Self::Denied),
            LiveToolAuthorityDecision::Unavailable => Some(Self::Unavailable),
            LiveToolAuthorityDecision::Allow | LiveToolAuthorityDecision::Ask => None,
        }
    }

    /// What the trace calls this refusal.
    #[must_use]
    pub const fn outcome(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::Unavailable => "unavailable",
        }
    }

    /// What the model is told the call was not run for.
    #[must_use]
    pub const fn not_executed(self) -> UnexecutedCall {
        match self {
            Self::Denied => UnexecutedCall::LiveAuthorityDenied,
            Self::Unavailable => UnexecutedCall::LiveAuthorityUnavailable,
        }
    }
}

/// What one action is decided against, once any live authority has been read.
#[derive(Debug, Clone, Copy)]
pub struct ActionAuthority<'grants> {
    /// How much the action asks before it does anything.
    pub permission_mode: PermissionMode,
    /// What has already been allowed, as this action sees it.
    pub grants: &'grants SessionGrants,
}

impl<'grants> ActionAuthority<'grants> {
    /// The authority for one action: the live one if there is one, else the turn's.
    #[must_use]
    pub fn of(
        live: Option<&'grants ResolvedLiveToolAuthority>,
        turn_mode: PermissionMode,
        session_grants: &'grants SessionGrants,
    ) -> Self {
        live.map_or(
            Self {
                permission_mode: turn_mode,
                grants: session_grants,
            },
            |resolved| Self {
                permission_mode: resolved.authority.permission_mode,
                grants: &resolved.authority.grants,
            },
        )
    }
}

/// The grants one call is actually executed under.
///
/// Nearly every call runs under exactly what the authority deciding it holds; only a file
/// mutation a person allowed just this once runs under more than that, and only for that one
/// call, which is why the widened set is owned and the ordinary one stays borrowed from the
/// authority.
#[derive(Debug, Clone)]
pub struct ExecutionGrants<'grants>(Cow<'grants, SessionGrants>);

impl<'grants> ExecutionGrants<'grants> {
    /// What one admitted call is executed against.
    #[must_use]
    pub fn of(
        action: &ActionAuthority<'grants>,
        authority: &ToolExecutionAuthority<'_>,
        human_approval: HumanApprovalProvenance,
    ) -> Self {
        let held = action.grants;
        let borrowed = Self(Cow::Borrowed(held));
        if human_approval != HumanApprovalProvenance::Once {
            return borrowed;
        }
        let ToolExecutionAuthority::FileMutation(mutation) = authority else {
            return borrowed;
        };
        let Some(offer) = mutation.grant_offer() else {
            return borrowed;
        };
        let mut widened = held.clone();
        append_frozen_file_mutation_grants(&mut widened, offer.grants());
        if widened.grants().len() == held.grants().len() {
            return borrowed;
        }
        Self(Cow::Owned(widened))
    }

    /// The grants themselves.
    #[must_use]
    pub fn grants(&self) -> &SessionGrants {
        &self.0
    }
}

/// Everything reading a child's authority is about.
///
/// None of them is chosen without the others, and two of them are paths, which is why the
/// workspace arrives as the root value object rather than as a second string beside the target.
#[derive(Debug, Clone, Copy)]
pub struct LiveAuthorityRequest<'action> {
    /// The call the authority is being read for.
    pub call: &'action ToolCall,
    /// Who the rules are asked about, for this call.
    pub identity: &'action CallPermissionIdentity,
    /// The workspace the action is judged inside.
    pub workspace_root: &'action WorkspaceRoot,
    /// What the rules are matched against, already resolved.
    pub target: &'action str,
}

/// Reads the authority in force for one action.
///
/// Neither is possible here: the identity has already settled both questions about the call,
/// and a caller without a provider has nothing to pass.
///
/// # Errors
///
/// [`AuthorityUnreadableError`] when the provider could not take the reading. The
/// reference writes `try` at all three of its call sites, so a reading that
/// fails stops the action rather than standing in for one.
pub async fn resolve_live_authority(
    provider: &dyn LiveToolAuthorityProvider,
    request: LiveAuthorityRequest<'_>,
) -> Result<ResolvedLiveToolAuthority, AuthorityUnreadableError> {
    provider
        .resolve(
            request.call,
            request.workspace_root,
            request.target,
            request.identity.target(),
        )
        .await
}

/// What a fresh reading of the live authority asks of a permission answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorityRevalidation {
    /// The answer was given under this authority and stands.
    Stands,
    /// The answer was given under this authority, which can no longer say
    /// anything, so the action is refused.
    Refused,
    /// The authority moved on, so the answer is asked for again under it.
    AskAgain,
}

impl AuthorityRevalidation {
    /// What a freshly read authority asks of an answer validated at a generation.
    #[must_use]
    pub const fn of(refreshed: &ResolvedLiveToolAuthority, validated_generation: u64) -> Self {
        if refreshed.authority.generation != validated_generation {
            return Self::AskAgain;
        }
        if refreshed.is_unavailable() {
            return Self::Refused;
        }
        Self::Stands
    }
}

/// The approval a person actually gave, carried across a revalidation.
///
/// An answer of "just this once" is the person's own and is not overwritten by anything a later
/// reading of the authority returns, because the second reading asked nobody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExactApproval(HumanApprovalProvenance);

impl ExactApproval {
    /// The approval an answer came back with.
    #[must_use]
    pub const fn of(provenance: HumanApprovalProvenance) -> Self {
        Self(provenance)
    }

    /// What the person gave.
    #[must_use]
    pub const fn provenance(self) -> HumanApprovalProvenance {
        self.0
    }

    /// Takes what the revalidation came back with, unless a person said "once".
    pub const fn revalidated(&mut self, provenance: HumanApprovalProvenance) {
        if !matches!(self.0, HumanApprovalProvenance::Once) {
            self.0 = provenance;
        }
    }
}

/// Whoever publishes the root session's live permission mode.
pub trait RootPermissionModeSnapshot {
    /// The mode the root is running under right now.
    fn snapshot_root_permission_mode(&self) -> PermissionMode;
}

/// The root's live mode, when the host publishes one.
#[must_use]
pub fn snapshot_root_permission_mode(snapshot: Option<&dyn RootPermissionModeSnapshot>) -> Option<PermissionMode> {
    snapshot.map(RootPermissionModeSnapshot::snapshot_root_permission_mode)
}

#[cfg(test)]
mod tests;
