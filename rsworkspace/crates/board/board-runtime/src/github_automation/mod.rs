//! Board-owned GitHub automation: configuration, confirmed issue links,
//! verified inbound observations, audits, and idempotent transition intents.

mod constants;

pub use board_domain::github_automation::{
    AuditEntry, AuditOutcome, AutomationAccess, AutomationReason, AutomationRule, AutomationTransition,
    BaseStatusTargetMapper, EvaluationContext, GITHUB_AUTOMATION_RULE_ID, GitHubAutomationError, GitHubAutomationState,
    IssueAutomationFacts, IssueLink, IssueLinkRole, MaintainerAuthority, NotificationRecord, OperationState,
    PendingVerification, PullRequestFacts, PullRequestNumber, PullRequestObservation, RepositoryId, ReviewObservation,
    ReviewState, RuleTargetReference, Settlement, TransitionOperation, WorkflowTarget, WorkflowTargetMapper,
};

use anyhow::Result;
use board_domain::github_automation::{GitHubAutomationCommand, GitHubAutomationEvent};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit, DecisionError, ReplayError};

use crate::Store;

pub(crate) use constants::AUTOMATION_PROFILE;

pub(crate) fn is_automation_actor(actor: &str) -> bool {
    actor
        .strip_suffix(AUTOMATION_PROFILE)
        .is_some_and(|prefix| prefix.ends_with('+'))
}

#[derive(Clone, Debug)]
pub enum GitHubAutomationInbound {
    PullRequest(PullRequestObservation),
    Review(ReviewObservation),
    VerificationPending(PendingVerification),
}

#[derive(Clone, Debug)]
pub struct SaveGitHubAutomationLink {
    pub expected_revision: u64,
    pub issue_id: String,
    pub repository_id: u64,
    pub pull_number: u64,
    pub role: String,
    pub confirmed: bool,
}

#[derive(Clone, Debug)]
pub struct RevokeGitHubAutomationLink {
    pub expected_revision: u64,
    pub issue_id: String,
    pub repository_id: u64,
    pub pull_number: u64,
}

#[derive(Clone, Debug, Default)]
pub struct GitHubAutomationSnapshot {
    pub rule: Option<AutomationRule>,
    pub links: Vec<IssueLink>,
    pub pull_requests: Vec<PullRequestFacts>,
    pub pending_verifications: Vec<PendingVerification>,
    pub audits: Vec<AuditEntry>,
    pub notifications: Vec<NotificationRecord>,
    pub target_references: Vec<RuleTargetReference>,
}

impl Store {
    pub(crate) async fn github_automation_state(&self, board: &str) -> Result<GitHubAutomationState> {
        self.github_automation
            .state::<GitHubAutomationState, GitHubAutomationEvent>(board)
            .await
    }

    pub(crate) async fn run_github_automation_intent(
        &self,
        board: &str,
        intent: board_domain::github_automation::AutomationIntent,
    ) -> Result<GitHubAutomationState> {
        let store = self.github_automation.store()?;
        let command = GitHubAutomationCommand::new(board, intent);
        let result = Box::pin(
            CommandExecution::new(&store, &command)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute(),
        )
        .await;
        match result {
            Ok(executed) => Ok(executed.into_state()),
            Err(CommandError::Decision(DecisionError::Decide(GitHubAutomationError::AlreadyApplied))) => {
                self.github_automation_state(board).await
            }
            Err(
                CommandError::Decision(DecisionError::Decide(error) | DecisionError::Evolve(error))
                | CommandError::Replay(ReplayError::Evolve(error)),
            ) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }
}
