#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use board_domain::board::{
    AccessContext, BoardAction, ChannelPath, ChannelPattern, Grant, Grantee, Permission, Principal,
};
use board_domain::gateway_ingress::{GatewayIntegration, ProviderLocation};
use board_domain::issue::{IssueStatus, NewIssue};
use trogon_decider_runtime::CommandId;
use uuid::Uuid;

use super::*;
use crate::gateway_ingress::GatewayDeliveryId;
use crate::github_automation::{
    AutomationAccess, AutomationReason, AutomationRule, AutomationTransition, EvaluationContext,
    GITHUB_AUTOMATION_RULE_ID, GitHubAutomationInbound, GitHubAutomationState, IssueAutomationFacts, IssueLink,
    IssueLinkRole, OperationState, PendingVerification, PullRequestNumber, PullRequestObservation, RepositoryId,
    ReviewObservation, ReviewState, TransitionOperation, WorkflowTarget,
};
use crate::test_support::Server;

const BOARD: &str = "brd-01jd0000000000000000000000";
const REPOSITORY: u64 = 987654321;
const INTEGRATION: &str = "acme";

fn caller(principal: Principal, permissions: &[Permission]) -> Caller {
    Caller {
        can_create_board: matches!(principal, Principal::Person(_)),
        access: AccessContext {
            principal,
            github: None,
            groups: BTreeSet::new(),
            role_cap: permissions.iter().copied().collect(),
            delegated_cap: None,
        },
        profile: None,
        profile_details: None,
        credential_until: None,
    }
}

struct Fixture {
    broker: Server,
    store: Store,
    manager: Caller,
    connector: Caller,
}

impl Fixture {
    async fn start() -> Result<Self> {
        let broker = Server::start().await;
        let store = Store::open(broker.jetstream().await).await?;
        let manager = caller(
            Principal::Person("manager".to_owned().try_into()?),
            &[Permission::Read, Permission::Post, Permission::Manage],
        );
        let connector = caller(
            Principal::Workload("connector".to_owned().try_into()?),
            &[Permission::Read, Permission::Post, Permission::Manage],
        );
        let channel: ChannelPath = "eng".parse()?;
        for action in [
            BoardAction::Create {
                name: "Engineering".into(),
            },
            BoardAction::CreateChannel { path: channel.clone() },
            BoardAction::Grant(Grant {
                id: "manager-channel".into(),
                pattern: ChannelPattern::Exact(channel.clone()),
                grantee: Grantee::Individual(manager.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            }),
            BoardAction::Grant(Grant {
                id: "connector".into(),
                pattern: ChannelPattern::Exact(channel),
                grantee: Grantee::Individual(connector.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            }),
        ] {
            store.mutate_board(BOARD, &manager, action).await?;
        }
        store
            .bind_gateway_location(&manager, integration(), location(), BOARD)
            .await?;
        Ok(Self {
            broker,
            store,
            manager,
            connector,
        })
    }

    async fn issue(&self, status: IssueStatus) -> Result<board_domain::issue::Issue> {
        self.issue_with_assignees(status, Default::default()).await
    }

    async fn issue_with_assignees(
        &self,
        status: IssueStatus,
        assignees: BTreeSet<String>,
    ) -> Result<board_domain::issue::Issue> {
        self.store
            .create_issue(
                BOARD,
                &self.manager,
                NewIssue {
                    channel: "eng".parse()?,
                    title: "Ship the verified change".into(),
                    body: String::new(),
                    status,
                    assignees,
                    labels: Default::default(),
                    fields: Default::default(),
                    issue_type: None,
                    milestone: None,
                    tenant: Default::default(),
                },
                None,
            )
            .await
    }

    fn rule(&self, enabled: bool) -> AutomationRule {
        AutomationRule {
            id: GITHUB_AUTOMATION_RULE_ID.into(),
            enabled,
            integration_id: INTEGRATION.into(),
            repository_id: RepositoryId::new(REPOSITORY).unwrap(),
            allowed_base_branch: "main".into(),
            required_approvals: 0,
            draft_target: WorkflowTarget::new(IssueStatus::InProgress, Some("implementing".into())),
            review_target: WorkflowTarget::new(IssueStatus::InReview, Some("review-step".into())),
            merge_target: WorkflowTarget::new(IssueStatus::Done, Some("done-step".into())),
            revision: 0,
        }
    }

    async fn save_rule(&self, rule: AutomationRule) -> Result<AutomationRule> {
        let revision = rule.revision;
        self.store
            .save_github_automation_rule(BOARD, &self.manager, revision, rule)
            .await
    }

    async fn link(&self, issue_id: &str, pull_number: u64) -> Result<IssueLink> {
        self.store
            .save_github_automation_link(
                BOARD,
                &self.manager,
                SaveGitHubAutomationLink {
                    expected_revision: 0,
                    issue_id: issue_id.into(),
                    repository_id: REPOSITORY,
                    pull_number,
                    role: IssueLinkRole::Closing.as_str().into(),
                    confirmed: true,
                },
            )
            .await
    }

    async fn evaluation(&self, caller: &Caller, links: &[IssueLink]) -> Result<EvaluationContext> {
        let board = self.store.board_state(BOARD).await?;
        let mut issues = BTreeMap::new();
        let mut access = BTreeMap::new();
        let mut maintainer_access = BTreeMap::new();
        for link in links {
            let issue = self.store.get_issue(BOARD, caller, &link.issue_id).await?;
            let rights = board.resolve(&caller.access, &issue.data.channel).permissions;
            access.insert(
                issue.id.clone(),
                AutomationAccess {
                    can_read: rights.contains(&Permission::Read),
                    can_post: rights.contains(&Permission::Post),
                    can_manage: rights.contains(&Permission::Manage),
                },
            );
            let authority = link.confirmed_by.access_context();
            maintainer_access.insert(
                link.key(),
                link.confirmed_by.role_cap.contains(&Permission::Manage)
                    && board
                        .resolve(&authority, &issue.data.channel)
                        .permissions
                        .contains(&Permission::Manage),
            );
            issues.insert(
                issue.id.clone(),
                IssueAutomationFacts {
                    issue_id: issue.id,
                    revision: issue.revision,
                    status: issue.data.status,
                    assignees: issue.data.assignees,
                    channel: issue.data.channel.as_str().to_owned(),
                },
            );
        }
        Ok(EvaluationContext {
            issues,
            access,
            maintainer_access,
            actor: caller.actor(),
            integration_id: INTEGRATION.into(),
            repository_bound: true,
            now_ms: 1,
        })
    }

    async fn plan_pull(&self, caller: &Caller, observation: PullRequestObservation) -> Result<()> {
        let state = self.store.github_automation_state(BOARD).await?;
        let links: Vec<_> = state.links_for_pull(&observation.key()).cloned().collect();
        let context = self.evaluation(caller, &links).await?;
        self.store
            .run_github_automation_intent(BOARD, super::super::intent::observe_pull_request(observation, context))
            .await?;
        Ok(())
    }

    async fn plan_review(&self, caller: &Caller, review: ReviewObservation) -> Result<()> {
        let state = self.store.github_automation_state(BOARD).await?;
        let links: Vec<_> = state.links_for_pull(&review.key()).cloned().collect();
        let context = self.evaluation(caller, &links).await?;
        self.store
            .run_github_automation_intent(BOARD, super::super::intent::observe_review(review, context))
            .await?;
        Ok(())
    }

    async fn state(&self) -> Result<GitHubAutomationState> {
        self.store.github_automation_state(BOARD).await
    }

    async fn status(&self, issue_id: &str) -> Result<IssueStatus> {
        Ok(self.store.get_issue(BOARD, &self.manager, issue_id).await?.data.status)
    }

    async fn revision(&self, issue_id: &str) -> Result<u64> {
        Ok(self.store.get_issue(BOARD, &self.manager, issue_id).await?.revision)
    }

    async fn settle(&self) -> Result<()> {
        self.store.settle_github_automation(BOARD, &self.manager).await
    }
}

fn integration() -> GatewayIntegration {
    GatewayIntegration::new("github", INTEGRATION).unwrap()
}

fn location() -> ProviderLocation {
    ProviderLocation::github_repository(REPOSITORY).unwrap()
}

fn at(value: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(value)
        .unwrap()
        .with_timezone(&chrono::Utc)
}

#[allow(clippy::too_many_arguments)]
fn observation(
    number: u64,
    trigger: AutomationTransition,
    state: &str,
    draft: bool,
    merged: bool,
    head: &str,
    updated_at: &str,
    delivery_id: &str,
) -> PullRequestObservation {
    PullRequestObservation {
        repository_id: RepositoryId::new(REPOSITORY).unwrap(),
        number: PullRequestNumber::new(number).unwrap(),
        state: state.into(),
        draft,
        merged,
        base_branch: "main".into(),
        head_sha: head.into(),
        merge_commit_sha: merged.then(|| format!("merge-{number}")),
        updated_at: at(updated_at),
        trigger,
        delivery_id: delivery_id.into(),
    }
}

fn review(number: u64, state: ReviewState, submitted_at: &str, delivery_id: &str) -> ReviewObservation {
    ReviewObservation {
        repository_id: RepositoryId::new(REPOSITORY).unwrap(),
        number: PullRequestNumber::new(number).unwrap(),
        review_id: 1,
        reviewer: "github:user:42".into(),
        bot: false,
        state,
        commit_id: Some("head-1".into()),
        submitted_at: at(submitted_at),
        delivery_id: delivery_id.into(),
    }
}

fn ready(number: u64, delivery_id: &str) -> PullRequestObservation {
    observation(
        number,
        AutomationTransition::ReadyForReview,
        "open",
        false,
        false,
        "head-1",
        "2026-12-02T09:00:00Z",
        delivery_id,
    )
}

fn merged(number: u64, delivery_id: &str) -> PullRequestObservation {
    observation(
        number,
        AutomationTransition::Merged,
        "closed",
        false,
        true,
        "head-1",
        "2026-12-02T10:00:00Z",
        delivery_id,
    )
}

async fn pending_operation(fixture: &Fixture, issue_id: &str) -> TransitionOperation {
    fixture
        .state()
        .await
        .unwrap()
        .operations
        .values()
        .find(|operation| operation.issue_id == issue_id && operation.state == OperationState::Pending)
        .cloned()
        .unwrap()
}

#[tokio::test]
async fn a_missing_issue_does_not_stall_other_pending_operations() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.save_rule(fixture.rule(true)).await?;
    let first = fixture.issue(IssueStatus::InProgress).await?;
    let second = fixture.issue(IssueStatus::InProgress).await?;
    fixture.link(&first.id, 1).await?;
    fixture.link(&second.id, 2).await?;
    fixture.plan_pull(&fixture.manager, ready(1, "ready-1")).await?;
    fixture.plan_pull(&fixture.manager, ready(2, "ready-2")).await?;

    let state = fixture.state().await?;
    assert_eq!(state.operations.len(), 2);
    let stalled_issue = state
        .operations
        .values()
        .find(|operation| operation.state == OperationState::Pending)
        .unwrap()
        .issue_id
        .clone();
    let survivor = if stalled_issue == first.id { &second } else { &first };
    let revision = fixture.revision(&stalled_issue).await?;
    fixture
        .store
        .delete_issue(BOARD, &fixture.manager, &stalled_issue, revision)
        .await?;

    fixture.settle().await?;

    let state = fixture.state().await?;
    assert!(
        state
            .operations
            .values()
            .all(|operation| operation.state != OperationState::Pending),
        "operations: {:#?}",
        state.operations
    );
    assert_eq!(fixture.status(&survivor.id).await?, IssueStatus::InReview);
    assert!(state.operations.values().any(|operation| {
        operation.issue_id == stalled_issue
            && operation.state == OperationState::Skipped
            && operation.blocked_reason == Some(AutomationReason::IssueUnavailable)
    }));
    Ok(())
}

#[tokio::test]
async fn unrelated_ingress_and_reevaluation_do_not_settle_the_operation() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.save_rule(fixture.rule(true)).await?;
    let issue = fixture.issue(IssueStatus::InProgress).await?;
    let other = fixture.issue(IssueStatus::InProgress).await?;
    fixture.link(&issue.id, 1).await?;
    fixture.link(&other.id, 2).await?;
    fixture.plan_pull(&fixture.manager, ready(1, "ready-1")).await?;
    let operation = pending_operation(&fixture, &issue.id).await;
    assert_eq!(operation.actor, fixture.manager.actor());

    let delivery = GatewayDeliveryId::new("pending-other").unwrap();
    let context = GatewayCommandContext {
        store: &fixture.store,
        caller: &fixture.connector,
        integration: &integration(),
        delivery_id: &delivery,
        board: BOARD,
        location: &location(),
        command_index: 0,
        command_id: CommandId::new(Uuid::from_u128(1)),
    };
    fixture
        .store
        .ingest_github_automation(
            &context,
            GitHubAutomationInbound::VerificationPending(PendingVerification {
                repository_id: RepositoryId::new(REPOSITORY).unwrap(),
                number: PullRequestNumber::new(2).unwrap(),
                reason: "current pull request state is unavailable".into(),
                delivery_id: "pending-other".into(),
                observed_at_ms: 1,
            }),
        )
        .await?;
    assert_eq!(fixture.status(&issue.id).await?, IssueStatus::InProgress);
    assert_eq!(
        pending_operation(&fixture, &issue.id).await.id,
        operation.id,
        "unrelated ingress must leave the operation pending"
    );

    fixture
        .store
        .reevaluate_github_automation(BOARD, &fixture.manager, Some(&other.id))
        .await?;
    assert_eq!(fixture.status(&issue.id).await?, IssueStatus::InProgress);
    assert_eq!(
        pending_operation(&fixture, &issue.id).await.id,
        operation.id,
        "re-evaluation of another issue must leave the operation pending"
    );

    fixture.settle().await?;
    assert_eq!(fixture.status(&issue.id).await?, IssueStatus::InReview);
    Ok(())
}

#[tokio::test]
async fn settlement_does_not_use_a_different_callers_permissions_or_identity() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.save_rule(fixture.rule(true)).await?;
    let issue = fixture.issue(IssueStatus::InProgress).await?;
    fixture.link(&issue.id, 1).await?;
    fixture.link(&issue.id, 2).await?;
    fixture.plan_pull(&fixture.manager, ready(1, "ready-1")).await?;
    let operation = pending_operation(&fixture, &issue.id).await;

    let delivery = GatewayDeliveryId::new("pending-same-issue").unwrap();
    let context = GatewayCommandContext {
        store: &fixture.store,
        caller: &fixture.connector,
        integration: &integration(),
        delivery_id: &delivery,
        board: BOARD,
        location: &location(),
        command_index: 0,
        command_id: CommandId::new(Uuid::from_u128(2)),
    };
    fixture
        .store
        .ingest_github_automation(
            &context,
            GitHubAutomationInbound::VerificationPending(PendingVerification {
                repository_id: RepositoryId::new(REPOSITORY).unwrap(),
                number: PullRequestNumber::new(2).unwrap(),
                reason: "current pull request state is unavailable".into(),
                delivery_id: "pending-same-issue".into(),
                observed_at_ms: 1,
            }),
        )
        .await?;

    assert_eq!(fixture.status(&issue.id).await?, IssueStatus::InProgress);
    assert_eq!(
        pending_operation(&fixture, &issue.id).await.id,
        operation.id,
        "an operation planned by the manager must not be settled by the connector"
    );
    Ok(())
}

#[tokio::test]
async fn disabled_rules_do_not_apply_a_previously_planned_operation() -> Result<()> {
    let fixture = Fixture::start().await?;
    let rule = fixture.save_rule(fixture.rule(true)).await?;
    let issue = fixture.issue(IssueStatus::InProgress).await?;
    fixture.link(&issue.id, 1).await?;
    fixture.plan_pull(&fixture.manager, ready(1, "ready-1")).await?;

    fixture.save_rule(AutomationRule { enabled: false, ..rule }).await?;
    fixture.settle().await?;

    assert_eq!(fixture.status(&issue.id).await?, IssueStatus::InProgress);
    let operation = fixture
        .state()
        .await?
        .operations
        .values()
        .find(|operation| operation.issue_id == issue.id)
        .cloned()
        .unwrap();
    assert_eq!(operation.state, OperationState::Skipped);
    assert_eq!(operation.blocked_reason, Some(AutomationReason::AutomationDisabled));
    Ok(())
}

#[tokio::test]
async fn revoked_links_do_not_apply_a_previously_planned_operation() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.save_rule(fixture.rule(true)).await?;
    let issue = fixture.issue(IssueStatus::InProgress).await?;
    let link = fixture.link(&issue.id, 1).await?;
    fixture.plan_pull(&fixture.manager, ready(1, "ready-1")).await?;

    fixture
        .store
        .revoke_github_automation_link(
            BOARD,
            &fixture.manager,
            RevokeGitHubAutomationLink {
                issue_id: issue.id.clone(),
                repository_id: REPOSITORY,
                pull_number: 1,
                expected_revision: link.revision,
            },
        )
        .await?;
    fixture.settle().await?;

    assert_eq!(fixture.status(&issue.id).await?, IssueStatus::InProgress);
    let operation = fixture
        .state()
        .await?
        .operations
        .values()
        .find(|operation| operation.issue_id == issue.id)
        .cloned()
        .unwrap();
    assert_eq!(operation.state, OperationState::Skipped);
    Ok(())
}

#[tokio::test]
async fn changed_approval_evidence_skips_the_stale_merge() -> Result<()> {
    let fixture = Fixture::start().await?;
    let mut rule = fixture.rule(true);
    rule.required_approvals = 1;
    fixture.save_rule(rule).await?;
    let issue = fixture.issue(IssueStatus::InProgress).await?;
    fixture.link(&issue.id, 1).await?;
    fixture
        .plan_review(
            &fixture.manager,
            review(1, ReviewState::Approved, "2026-12-02T09:00:30Z", "review-1"),
        )
        .await?;
    fixture.plan_pull(&fixture.manager, merged(1, "merge-1")).await?;
    assert_eq!(
        pending_operation(&fixture, &issue.id).await.target.base_status,
        IssueStatus::Done
    );

    fixture
        .plan_review(
            &fixture.manager,
            review(1, ReviewState::Dismissed, "2026-12-02T10:00:30Z", "review-dismissed"),
        )
        .await?;
    fixture.settle().await?;

    assert_eq!(fixture.status(&issue.id).await?, IssueStatus::InProgress);
    let operation = fixture
        .state()
        .await?
        .operations
        .values()
        .find(|operation| operation.issue_id == issue.id)
        .cloned()
        .unwrap();
    assert_eq!(operation.state, OperationState::Skipped);
    assert_eq!(operation.blocked_reason, Some(AutomationReason::ApprovalMissing));
    Ok(())
}

#[tokio::test]
async fn newer_evidence_supersedes_the_interrupted_operation() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.save_rule(fixture.rule(true)).await?;
    let issue = fixture.issue(IssueStatus::InProgress).await?;
    fixture.link(&issue.id, 1).await?;
    fixture.plan_pull(&fixture.manager, ready(1, "ready-1")).await?;
    fixture.plan_pull(&fixture.manager, merged(1, "merge-1")).await?;
    assert_eq!(fixture.state().await?.operations.len(), 2);

    fixture.settle().await?;

    let state = fixture.state().await?;
    let ready = state
        .operations
        .values()
        .find(|operation| operation.target.base_status == IssueStatus::InReview)
        .unwrap();
    let merge = state
        .operations
        .values()
        .find(|operation| operation.target.base_status == IssueStatus::Done)
        .unwrap();
    assert_eq!(ready.state, OperationState::Skipped);
    assert_eq!(ready.blocked_reason, Some(AutomationReason::StaleObservation));
    assert_eq!(merge.state, OperationState::Applied);
    assert_eq!(fixture.status(&issue.id).await?, IssueStatus::Done);
    Ok(())
}

#[tokio::test]
async fn lost_acknowledgement_retry_applies_the_pending_operation_once() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.save_rule(fixture.rule(true)).await?;
    let issue = fixture.issue(IssueStatus::InProgress).await?;
    fixture.link(&issue.id, 1).await?;
    fixture.plan_pull(&fixture.manager, ready(1, "ready-1")).await?;
    let operation = pending_operation(&fixture, &issue.id).await;

    fixture.settle().await?;
    assert_eq!(fixture.status(&issue.id).await?, IssueStatus::InReview);
    let revision = fixture.revision(&issue.id).await?;
    fixture.settle().await?;

    assert_eq!(fixture.revision(&issue.id).await?, revision);
    let state = fixture.state().await?;
    assert_eq!(
        state
            .operations
            .values()
            .filter(|candidate| candidate.id == operation.id && candidate.state == OperationState::Applied)
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn obsolete_notifications_are_suppressed_instead_of_posted() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.save_rule(fixture.rule(true)).await?;
    let assignee = fixture.manager.actor();
    let issue = fixture
        .issue_with_assignees(IssueStatus::InProgress, BTreeSet::from([assignee]))
        .await?;
    fixture.link(&issue.id, 1).await?;
    fixture
        .plan_pull(
            &fixture.manager,
            observation(
                1,
                AutomationTransition::ClosedUnmerged,
                "closed",
                false,
                false,
                "head-1",
                "2026-12-02T09:00:00Z",
                "closed-1",
            ),
        )
        .await?;
    assert_eq!(fixture.state().await?.notifications.len(), 1);

    fixture
        .plan_pull(
            &fixture.manager,
            observation(
                1,
                AutomationTransition::Reopened,
                "open",
                false,
                false,
                "head-1",
                "2026-12-02T09:01:00Z",
                "reopened-1",
            ),
        )
        .await?;
    fixture
        .store
        .deliver_github_automation_notifications(BOARD, &fixture.manager)
        .await?;

    let state = fixture.state().await?;
    assert!(state.notifications.values().all(|notification| notification.sent));
    let thread = fixture.store.thread_state(BOARD, &issue.id).await?;
    assert!(!thread.messages().any(|message| {
        message
            .content
            .as_option()
            .is_some_and(|content| content.markdown.contains("closed without merging"))
    }));
    Ok(())
}

#[tokio::test]
async fn recovery_receipt_records_a_merge_committed_before_settlement() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.save_rule(fixture.rule(true)).await?;
    let issue = fixture.issue(IssueStatus::InProgress).await?;
    fixture.link(&issue.id, 1).await?;
    fixture.plan_pull(&fixture.manager, merged(1, "merge")).await?;
    let operation = pending_operation(&fixture, &issue.id).await;

    // Lose the acknowledgement between the issue append and automation settlement.
    let applied = fixture
        .store
        .apply_github_automation_status(BOARD, &fixture.manager, &operation)
        .await?;
    assert_eq!(applied.data.status, IssueStatus::Done);
    assert_eq!(pending_operation(&fixture, &issue.id).await.id, operation.id);
    let reopened_store = Store::open(fixture.broker.jetstream().await).await?;
    reopened_store.settle_github_automation(BOARD, &fixture.manager).await?;
    fixture.settle().await?;

    assert_eq!(fixture.revision(&issue.id).await?, applied.revision);
    let state = fixture.state().await?;
    let settled = &state.operations[&operation.id];
    assert_eq!(settled.state, OperationState::Applied, "{:?}", settled.blocked_reason);
    assert_eq!(settled.resulting_issue_revision, Some(applied.revision));
    assert_eq!(
        state.links[&operation.link_key].completion_operation_id.as_deref(),
        Some(operation.id.as_str())
    );
    assert_eq!(
        state
            .audits
            .iter()
            .filter(|audit| audit.outcome == crate::github_automation::AuditOutcome::Applied)
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn recovery_receipt_preserves_a_later_manual_change_after_rule_disable() -> Result<()> {
    let fixture = Fixture::start().await?;
    let rule = fixture.save_rule(fixture.rule(true)).await?;
    let issue = fixture.issue(IssueStatus::InProgress).await?;
    fixture.link(&issue.id, 1).await?;
    fixture.plan_pull(&fixture.manager, ready(1, "ready")).await?;
    let operation = pending_operation(&fixture, &issue.id).await;
    let applied = fixture
        .store
        .apply_github_automation_status(BOARD, &fixture.manager, &operation)
        .await?;
    let manual = fixture
        .store
        .update_issue(
            BOARD,
            &fixture.manager,
            &issue.id,
            Some(applied.revision),
            vec![board_domain::issue::IssueChange::Status(IssueStatus::Todo)],
            None,
        )
        .await?;
    fixture.save_rule(AutomationRule { enabled: false, ..rule }).await?;
    fixture.settle().await?;
    assert_eq!(fixture.revision(&issue.id).await?, manual.revision);
    assert_eq!(fixture.status(&issue.id).await?, IssueStatus::Todo);
    let state = fixture.state().await?;
    let settled = &state.operations[&operation.id];
    assert_eq!(settled.state, OperationState::Applied, "{:?}", settled.blocked_reason);
    assert_eq!(settled.resulting_issue_revision, Some(applied.revision));
    Ok(())
}

#[tokio::test]
async fn matching_manual_closure_is_not_automation_evidence() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.save_rule(fixture.rule(true)).await?;
    let issue = fixture.issue(IssueStatus::InProgress).await?;
    fixture.link(&issue.id, 1).await?;
    fixture.plan_pull(&fixture.manager, merged(1, "merge")).await?;
    let operation = pending_operation(&fixture, &issue.id).await;
    fixture
        .store
        .update_issue(
            BOARD,
            &fixture.manager,
            &issue.id,
            Some(issue.revision),
            vec![board_domain::issue::IssueChange::Status(IssueStatus::Done)],
            None,
        )
        .await?;
    fixture.settle().await?;
    let state = fixture.state().await?;
    assert_eq!(state.operations[&operation.id].state, OperationState::Skipped);
    assert!(state.links[&operation.link_key].completion_operation_id.is_none());
    Ok(())
}

#[tokio::test]
async fn recovery_receipt_for_a_merge_does_not_credit_an_older_review_transition() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.save_rule(fixture.rule(true)).await?;
    let issue = fixture.issue(IssueStatus::InProgress).await?;
    fixture.link(&issue.id, 1).await?;
    fixture.plan_pull(&fixture.manager, ready(1, "ready")).await?;
    let earlier = pending_operation(&fixture, &issue.id).await;
    fixture.plan_pull(&fixture.manager, merged(1, "merge")).await?;

    // Settle the merge first, independent of how the operation IDs sort.
    let state = fixture.state().await?;
    let merge = state
        .operations
        .values()
        .find(|op| op.target.base_status == IssueStatus::Done)
        .unwrap();
    let applied = fixture
        .store
        .apply_github_automation_status(BOARD, &fixture.manager, merge)
        .await?;
    fixture
        .store
        .run_github_automation_intent(
            BOARD,
            super::super::intent::settle(
                merge.id.clone(),
                Settlement::Applied {
                    issue_revision: applied.revision,
                },
                clock_ms()?,
            ),
        )
        .await?;
    fixture.settle().await?;
    let result = fixture.state().await?;
    let review = &result.operations[&earlier.id];
    assert_eq!(review.state, OperationState::Skipped);
    assert_eq!(review.blocked_reason, Some(AutomationReason::StaleObservation));
    assert_eq!(fixture.revision(&issue.id).await?, applied.revision);
    Ok(())
}
