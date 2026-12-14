#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::Result;
use board_domain::board::{
    AccessContext, BoardAction, ChannelPath, ChannelPattern, Grant, Grantee, Permission, Principal,
};
use board_domain::gateway_ingress::{GatewayIntegration, ProviderLocation};
use board_domain::issue::{IssueChange, IssueStatus, NewIssue};
use board_domain::task::TaskCommand;
use board_domain::thread::{Content, ThreadAction};
use board_runtime::feed::{EventFilter, Feed};
use board_runtime::gateway_ingress::github::{
    GitHubAutomationInbound, GitHubCommand, GitHubCommandExecutor,
};
use board_runtime::gateway_ingress::{
    GatewayCommandContext, GatewayCommandError, GatewayCommandExecutor as _, GatewayDeliveryId,
};
use board_runtime::github_automation::{
    AutomationRule, AutomationTransition, GitHubAutomationSnapshot, IssueLinkRole, PullRequestNumber,
    PullRequestObservation, RepositoryId, ReviewObservation, ReviewState, WorkflowTarget,
    GITHUB_AUTOMATION_RULE_ID,
};
use board_runtime::issues::work::{LinkRequest, WorkKind, WorkState};
use board_runtime::test_support::Server;
use board_runtime::{Store, access::Caller};
use chrono::{DateTime, Utc};
use tokio::time::{sleep, timeout};
use trogon_decider_runtime::CommandId;
use uuid::Uuid;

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
    _broker: Server,
    store: Store,
    manager: Caller,
    connector: Caller,
    reader: Caller,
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
        let reader = caller(
            Principal::Workload("reader".to_owned().try_into()?),
            &[Permission::Read, Permission::Post],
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
                pattern: ChannelPattern::Exact(channel.clone()),
                grantee: Grantee::Individual(connector.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            }),
            BoardAction::Grant(Grant {
                id: "reader".into(),
                pattern: ChannelPattern::Exact(channel),
                grantee: Grantee::Individual(reader.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post]),
            }),
        ] {
            store.mutate_board(BOARD, &manager, action).await?;
        }
        store
            .bind_gateway_location(&manager, integration(), location(), BOARD)
            .await?;
        Ok(Self {
            _broker: broker,
            store,
            manager,
            connector,
            reader,
        })
    }

    async fn issue(&self, status: IssueStatus, assignees: BTreeSet<String>) -> Result<board_domain::issue::Issue> {
        self.store
            .create_issue(
                BOARD,
                &self.manager,
                NewIssue {
                    channel: "eng".parse()?,
                    title: "Ship the verified change".into(),
                    body: "A pull request mentions this issue but is not authority.".into(),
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
        self.store
            .save_github_automation_rule(BOARD, &self.manager, rule.revision, rule)
            .await
    }

    async fn link(
        &self,
        issue_id: &str,
        pull_number: u64,
        role: IssueLinkRole,
        confirmed: bool,
    ) -> Result<board_runtime::github_automation::IssueLink> {
        self.store
            .save_github_automation_link(
                BOARD,
                &self.manager,
                board_runtime::github_automation::SaveGitHubAutomationLink {
                    expected_revision: 0,
                    issue_id: issue_id.into(),
                    repository_id: REPOSITORY,
                    pull_number,
                    role: role.as_str().into(),
                    confirmed,
                },
            )
            .await
    }

    async fn snapshot(&self) -> Result<GitHubAutomationSnapshot> {
        self.store.github_automation_snapshot(BOARD, &self.manager).await
    }
}

fn integration() -> GatewayIntegration {
    GatewayIntegration::new("github", INTEGRATION).unwrap()
}

fn location() -> ProviderLocation {
    ProviderLocation::github_repository(REPOSITORY).unwrap()
}

fn at(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value).unwrap().with_timezone(&Utc)
}

#[allow(clippy::too_many_arguments)]
fn observation(
    number: u64,
    trigger: AutomationTransition,
    state: &str,
    draft: bool,
    merged: bool,
    branch: &str,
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
        base_branch: branch.into(),
        head_sha: head.into(),
        merge_commit_sha: merged.then(|| format!("merge-{number}")),
        updated_at: at(updated_at),
        trigger,
        delivery_id: delivery_id.into(),
    }
}

fn review(number: u64, head: &str, submitted_at: &str, delivery_id: &str) -> ReviewObservation {
    ReviewObservation {
        repository_id: RepositoryId::new(REPOSITORY).unwrap(),
        number: PullRequestNumber::new(number).unwrap(),
        review_id: 1,
        reviewer: "github:user:42".into(),
        bot: false,
        state: ReviewState::Approved,
        commit_id: Some(head.into()),
        submitted_at: at(submitted_at),
        delivery_id: delivery_id.into(),
    }
}

async fn execute_as(
    fixture: &Fixture,
    caller: &Caller,
    inbound: GitHubAutomationInbound,
    delivery_id: &str,
    command_id: u128,
) -> Result<(), GatewayCommandError> {
    let integration = integration();
    let location = location();
    let delivery = GatewayDeliveryId::new(delivery_id).unwrap();
    let context = GatewayCommandContext {
        store: &fixture.store,
        caller,
        integration: &integration,
        delivery_id: &delivery,
        board: BOARD,
        location: &location,
        command_index: 0,
        command_id: CommandId::new(Uuid::from_u128(command_id)),
    };
    GitHubCommandExecutor
        .execute(GitHubCommand::Automation(inbound), context)
        .await
}

async fn execute(
    fixture: &Fixture,
    inbound: GitHubAutomationInbound,
    delivery_id: &str,
    command_id: u128,
) -> Result<(), GatewayCommandError> {
    execute_as(fixture, &fixture.connector, inbound, delivery_id, command_id).await
}

async fn status(fixture: &Fixture, issue_id: &str) -> Result<IssueStatus> {
    Ok(fixture
        .store
        .get_issue(BOARD, &fixture.manager, issue_id)
        .await?
        .data
        .status)
}

async fn issue_revision(fixture: &Fixture, issue_id: &str) -> Result<u64> {
    Ok(fixture
        .store
        .get_issue(BOARD, &fixture.manager, issue_id)
        .await?
        .revision)
}

async fn create_task(fixture: &Fixture, task_id: &str) -> Result<()> {
    fixture
        .store
        .write_message(
            BOARD,
            &fixture.manager,
            task_id,
            None,
            ThreadAction::CreateTask {
                channel: "eng".into(),
                content: Content {
                    markdown: "Complete the linked implementation".into(),
                    ..Default::default()
                },
                labels: Default::default(),
                needs: Default::default(),
                assignee: Some(fixture.manager.actor()),
            },
        )
        .await?;
    Ok(())
}

async fn finish_task(fixture: &Fixture, task_id: &str, key: &str) -> Result<()> {
    fixture
        .store
        .write_message(
            BOARD,
            &fixture.manager,
            task_id,
            Some(key.into()),
            ThreadAction::Task {
                command: TaskCommand::Complete { epoch: 1 },
                now_ms: 0,
            },
        )
        .await?;
    Ok(())
}

async fn link_execution(fixture: &Fixture, issue_id: &str, task_id: &str, revision: u64) -> Result<()> {
    fixture
        .store
        .link_issue_work(
            BOARD,
            &fixture.manager,
            LinkRequest {
                issue_id,
                task_id,
                kind: WorkKind::Execution,
                closes_issue: true,
                if_revision: revision,
            },
            async |_, _, _| Ok(fixture.manager.clone()),
        )
        .await?;
    Ok(())
}

async fn closed_events(fixture: &Fixture, issue_id: &str) -> Result<usize> {
    let events = Feed::new(&fixture.store)
        .read(
            BOARD,
            &fixture.manager.access,
            None,
            &EventFilter {
                kinds: ["issue.closed".into()].into(),
                thread: Some(issue_id.into()),
                ..Default::default()
            },
            50,
        )
        .await?;
    Ok(events.len())
}

#[tokio::test]
async fn disabled_unconfirmed_and_text_only_links_do_not_change_status() -> Result<()> {
    let fixture = Fixture::start().await?;
    let issue = fixture.issue(IssueStatus::InProgress, Default::default()).await?;
    let rule = fixture.rule(false);
    let saved = fixture.save_rule(rule.clone()).await?;
    fixture
        .link(&issue.id, 23, IssueLinkRole::Closing, true)
        .await?;

    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            23,
            AutomationTransition::ReadyForReview,
            "open",
            false,
            false,
            "main",
            "head-1",
            "2026-12-02T09:00:00Z",
            "delivery-disabled",
        )),
        "delivery-disabled",
        1,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::InProgress);

    let enabled = fixture.save_rule(AutomationRule {
        enabled: true,
        revision: saved.revision,
        ..rule
    }).await?;
    assert_eq!(enabled.revision, 2);
    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            23,
            AutomationTransition::ReadyForReview,
            "open",
            false,
            false,
            "main",
            "head-1",
            "2026-12-02T09:00:00Z",
            "delivery-enabled",
        )),
        "delivery-enabled",
        2,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::InReview);

    let unconfirmed_issue = fixture.issue(IssueStatus::InProgress, Default::default()).await?;
    fixture
        .link(&unconfirmed_issue.id, 24, IssueLinkRole::Closing, false)
        .await?;
    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            24,
            AutomationTransition::ReadyForReview,
            "open",
            false,
            false,
            "main",
            "head-2",
            "2026-12-02T09:01:00Z",
            "delivery-unconfirmed",
        )),
        "delivery-unconfirmed",
        3,
    )
    .await?;
    assert_eq!(
        status(&fixture, &unconfirmed_issue.id).await?,
        IssueStatus::InProgress
    );

    let before = issue_revision(&fixture, &issue.id).await?;
    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            999,
            AutomationTransition::Merged,
            "closed",
            false,
            true,
            "main",
            "head-text",
            "2026-12-02T09:02:00Z",
            "delivery-text-only",
        )),
        "delivery-text-only",
        4,
    )
    .await?;
    assert_eq!(issue_revision(&fixture, &issue.id).await?, before);
    Ok(())
}

#[tokio::test]
async fn merge_waits_for_every_closing_pull_request_and_required_approval() -> Result<()> {
    let fixture = Fixture::start().await?;
    let issue = fixture.issue(IssueStatus::InProgress, Default::default()).await?;
    let mut rule = fixture.rule(true);
    rule.required_approvals = 1;
    let rule = fixture.save_rule(rule).await?;
    fixture.link(&issue.id, 1, IssueLinkRole::Closing, true).await?;
    fixture.link(&issue.id, 2, IssueLinkRole::Closing, true).await?;
    fixture
        .link(&issue.id, 3, IssueLinkRole::Informational, true)
        .await?;

    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            1,
            AutomationTransition::Merged,
            "closed",
            false,
            true,
            "main",
            "head-1",
            "2026-12-02T10:00:00Z",
            "merge-1",
        )),
        "merge-1",
        10,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::InProgress);

    execute(
        &fixture,
        GitHubAutomationInbound::Review(review(1, "head-1", "2026-12-02T10:00:30Z", "review-1")),
        "review-1",
        11,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::InProgress);

    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            2,
            AutomationTransition::Merged,
            "closed",
            false,
            true,
            "main",
            "head-2",
            "2026-12-02T10:01:00Z",
            "merge-2",
        )),
        "merge-2",
        12,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::InProgress);

    execute(
        &fixture,
        GitHubAutomationInbound::Review(review(2, "head-2", "2026-12-02T10:01:30Z", "review-2")),
        "review-2",
        13,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::Done);
    let revision = issue_revision(&fixture, &issue.id).await?;

    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            2,
            AutomationTransition::Merged,
            "closed",
            false,
            true,
            "main",
            "head-2",
            "2026-12-02T10:01:00Z",
            "merge-2-replay",
        )),
        "merge-2-replay",
        14,
    )
    .await?;
    assert_eq!(issue_revision(&fixture, &issue.id).await?, revision);

    let snapshot = fixture.snapshot().await?;
    let applied: Vec<_> = snapshot
        .audits
        .iter()
        .filter(|audit| audit.issue_id == issue.id && audit.outcome == board_runtime::github_automation::AuditOutcome::Applied)
        .collect();
    assert_eq!(applied.len(), 1);
    let audit = applied[0];
    assert_eq!(audit.rule_version, rule.revision);
    assert_eq!(audit.previous_status, Some(IssueStatus::InProgress));
    assert_eq!(audit.resulting_status, Some(IssueStatus::Done));
    assert_eq!(audit.step_id.as_deref(), Some("done-step"));
    assert_eq!(audit.trigger, AutomationTransition::ReviewSubmitted);
    Ok(())
}

#[tokio::test]
async fn excluded_branch_and_changed_permissions_skip_then_reevaluate() -> Result<()> {
    let fixture = Fixture::start().await?;
    let issue = fixture.issue(IssueStatus::InProgress, Default::default()).await?;
    let rule = fixture.save_rule(fixture.rule(true)).await?;
    fixture.link(&issue.id, 31, IssueLinkRole::Closing, true).await?;

    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            31,
            AutomationTransition::Merged,
            "closed",
            false,
            true,
            "release",
            "head-release",
            "2026-12-02T11:00:00Z",
            "branch-excluded",
        )),
        "branch-excluded",
        20,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::InProgress);
    assert!(
        fixture
            .snapshot()
            .await?
            .audits
            .iter()
            .any(|audit| audit.reason == Some(board_runtime::github_automation::AutomationReason::BranchExcluded))
    );

    let mut changed = rule.clone();
    changed.allowed_base_branch = "release".into();
    fixture.save_rule(changed).await?;
    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            31,
            AutomationTransition::Merged,
            "closed",
            false,
            true,
            "release",
            "head-release",
            "2026-12-02T11:00:00Z",
            "branch-allowed",
        )),
        "branch-allowed",
        21,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::Done);

    let other = fixture.issue(IssueStatus::InProgress, Default::default()).await?;
    fixture.link(&other.id, 32, IssueLinkRole::Closing, true).await?;
    execute_as(
        &fixture,
        &fixture.reader,
        GitHubAutomationInbound::PullRequest(observation(
            32,
            AutomationTransition::Merged,
            "closed",
            false,
            true,
            "release",
            "head-reader",
            "2026-12-02T11:01:00Z",
            "permission-changed",
        )),
        "permission-changed",
        22,
    )
    .await?;
    assert_eq!(status(&fixture, &other.id).await?, IssueStatus::InProgress);
    assert!(
        fixture
            .snapshot()
            .await?
            .audits
            .iter()
            .any(|audit| audit.reason == Some(board_runtime::github_automation::AutomationReason::PermissionChanged))
    );

    fixture
        .store
        .reevaluate_github_automation(BOARD, &fixture.manager, Some(&other.id))
        .await?;
    assert_eq!(status(&fixture, &other.id).await?, IssueStatus::Done);
    Ok(())
}

#[tokio::test]
async fn stale_replay_and_manual_reopen_are_preserved() -> Result<()> {
    let fixture = Fixture::start().await?;
    let issue = fixture.issue(IssueStatus::InProgress, Default::default()).await?;
    fixture.save_rule(fixture.rule(true)).await?;
    fixture.link(&issue.id, 41, IssueLinkRole::Closing, true).await?;

    let merged = observation(
        41,
        AutomationTransition::Merged,
        "closed",
        false,
        true,
        "main",
        "head-old",
        "2026-12-02T12:00:00Z",
        "merge-old",
    );
    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(merged.clone()),
        "merge-old",
        30,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::Done);
    let done_revision = issue_revision(&fixture, &issue.id).await?;

    let reopened = fixture
        .store
        .update_issue(
            BOARD,
            &fixture.manager,
            &issue.id,
            Some(done_revision),
            vec![IssueChange::Status(IssueStatus::InProgress)],
            None,
        )
        .await?;

    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(PullRequestObservation {
            delivery_id: "merge-old-replay".into(),
            ..merged
        }),
        "merge-old-replay",
        31,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::InProgress);

    fixture
        .store
        .reevaluate_github_automation(BOARD, &fixture.manager, Some(&issue.id))
        .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::InProgress);
    assert!(
        fixture
            .snapshot()
            .await?
            .audits
            .iter()
            .any(|audit| audit.reason == Some(board_runtime::github_automation::AutomationReason::ManualOverride))
    );

    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            41,
            AutomationTransition::ConvertedToDraft,
            "open",
            true,
            false,
            "main",
            "head-draft",
            "2026-12-02T11:59:00Z",
            "draft-older",
        )),
        "draft-older",
        32,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::InProgress);
    assert_eq!(issue_revision(&fixture, &issue.id).await?, reopened.revision);
    Ok(())
}

#[tokio::test]
async fn pending_verification_and_retry_have_one_effect() -> Result<()> {
    let fixture = Fixture::start().await?;
    let issue = fixture.issue(IssueStatus::InProgress, Default::default()).await?;
    fixture.save_rule(fixture.rule(true)).await?;
    fixture.link(&issue.id, 51, IssueLinkRole::Closing, true).await?;

    execute(
        &fixture,
        GitHubAutomationInbound::VerificationPending(board_runtime::github_automation::PendingVerification {
            repository_id: RepositoryId::new(REPOSITORY).unwrap(),
            number: PullRequestNumber::new(51).unwrap(),
            reason: "current pull request state is unavailable".into(),
            delivery_id: "pending".into(),
            observed_at_ms: 1,
        }),
        "pending",
        40,
    )
    .await?;
    assert!(
        !fixture
            .snapshot()
            .await?
            .pending_verifications
            .is_empty()
    );
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::InProgress);

    let merged = observation(
        51,
        AutomationTransition::Merged,
        "closed",
        false,
        true,
        "main",
        "head-retry",
        "2026-12-02T13:00:00Z",
        "retry-merge",
    );
    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(merged.clone()),
        "retry-merge",
        41,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::Done);
    let revision = issue_revision(&fixture, &issue.id).await?;
    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(merged),
        "retry-merge",
        41,
    )
    .await?;
    assert_eq!(issue_revision(&fixture, &issue.id).await?, revision);
    assert!(
        fixture
            .snapshot()
            .await?
            .pending_verifications
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn closed_unmerged_notifies_once_and_reopened_leaves_closed_issues_unchanged() -> Result<()> {
    let fixture = Fixture::start().await?;
    let assignees = BTreeSet::from([fixture.manager.actor()]);
    let issue = fixture.issue(IssueStatus::InProgress, assignees.clone()).await?;
    fixture.save_rule(fixture.rule(true)).await?;
    fixture.link(&issue.id, 61, IssueLinkRole::Closing, true).await?;

    let closed = observation(
        61,
        AutomationTransition::ClosedUnmerged,
        "closed",
        false,
        false,
        "main",
        "head-closed",
        "2026-12-02T14:00:00Z",
        "closed-unmerged",
    );
    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(closed.clone()),
        "closed-unmerged",
        50,
    )
    .await?;
    assert_eq!(status(&fixture, &issue.id).await?, IssueStatus::InProgress);
    let snapshot = fixture.snapshot().await?;
    assert_eq!(snapshot.notifications.len(), 1);
    assert!(snapshot.notifications[0].sent);
    let thread = fixture.store.thread_state(BOARD, &issue.id).await?;
    assert!(thread.messages().any(|message| {
        message
            .content
            .as_option()
            .is_some_and(|content| content.markdown.contains("closed without merging"))
    }));

    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(closed),
        "closed-unmerged-replay",
        51,
    )
    .await?;
    assert_eq!(fixture.snapshot().await?.notifications.len(), 1);

    let closed_issue = fixture
        .store
        .update_issue(
            BOARD,
            &fixture.manager,
            &issue.id,
            Some(issue_revision(&fixture, &issue.id).await?),
            vec![IssueChange::Status(IssueStatus::NotPlanned)],
            None,
        )
        .await?;
    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            61,
            AutomationTransition::Reopened,
            "open",
            false,
            false,
            "main",
            "head-reopened",
            "2026-12-02T14:01:00Z",
            "reopened",
        )),
        "reopened",
        52,
    )
    .await?;
    assert_eq!(
        status(&fixture, &issue.id).await?,
        IssueStatus::NotPlanned
    );
    assert_eq!(issue_revision(&fixture, &issue.id).await?, closed_issue.revision);
    Ok(())
}

#[tokio::test]
async fn task_completion_and_merge_preserve_one_issue_completion() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.save_rule(fixture.rule(true)).await?;

    let merge_first = fixture.issue(IssueStatus::InProgress, Default::default()).await?;
    fixture
        .link(&merge_first.id, 71, IssueLinkRole::Closing, true)
        .await?;
    create_task(&fixture, "thr-01jd0000000000000000000011").await?;
    link_execution(
        &fixture,
        &merge_first.id,
        "thr-01jd0000000000000000000011",
        merge_first.revision,
    )
    .await?;
    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            71,
            AutomationTransition::Merged,
            "closed",
            false,
            true,
            "main",
            "head-merge-first",
            "2026-12-02T15:00:00Z",
            "merge-first",
        )),
        "merge-first",
        60,
    )
    .await?;
    assert_eq!(status(&fixture, &merge_first.id).await?, IssueStatus::Done);
    fixture
        .store
        .write_message(
            BOARD,
            &fixture.manager,
            "thr-01jd0000000000000000000011",
            Some("claim-1".into()),
            ThreadAction::Task {
                command: TaskCommand::Claim { lease_ms: 60_000 },
                now_ms: 0,
            },
        )
        .await?;
    finish_task(&fixture, "thr-01jd0000000000000000000011", "finish-1").await?;
    timeout(Duration::from_secs(5), async {
        loop {
            let work = fixture
                .store
                .list_issue_work(BOARD, &fixture.manager, &merge_first.id)
                .await?;
            if work.first().is_some_and(|link| link.state == WorkState::Completed) {
                return Ok::<(), anyhow::Error>(());
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    assert_eq!(status(&fixture, &merge_first.id).await?, IssueStatus::Done);
    assert_eq!(closed_events(&fixture, &merge_first.id).await?, 1);

    let task_first = fixture.issue(IssueStatus::InProgress, Default::default()).await?;
    fixture
        .link(&task_first.id, 72, IssueLinkRole::Closing, true)
        .await?;
    create_task(&fixture, "thr-01jd0000000000000000000012").await?;
    link_execution(
        &fixture,
        &task_first.id,
        "thr-01jd0000000000000000000012",
        task_first.revision,
    )
    .await?;
    fixture
        .store
        .write_message(
            BOARD,
            &fixture.manager,
            "thr-01jd0000000000000000000012",
            Some("claim-2".into()),
            ThreadAction::Task {
                command: TaskCommand::Claim { lease_ms: 60_000 },
                now_ms: 0,
            },
        )
        .await?;
    finish_task(&fixture, "thr-01jd0000000000000000000012", "finish-2").await?;
    timeout(Duration::from_secs(5), async {
        loop {
            let work = fixture
                .store
                .list_issue_work(BOARD, &fixture.manager, &task_first.id)
                .await?;
            if work.first().is_some_and(|link| link.state == WorkState::Completed) {
                return Ok::<(), anyhow::Error>(());
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    assert_eq!(status(&fixture, &task_first.id).await?, IssueStatus::Done);
    let task_closed_revision = issue_revision(&fixture, &task_first.id).await?;
    execute(
        &fixture,
        GitHubAutomationInbound::PullRequest(observation(
            72,
            AutomationTransition::Merged,
            "closed",
            false,
            true,
            "main",
            "head-task-first",
            "2026-12-02T15:01:00Z",
            "merge-task-first",
        )),
        "merge-task-first",
        61,
    )
    .await?;
    assert_eq!(status(&fixture, &task_first.id).await?, IssueStatus::Done);
    assert_eq!(issue_revision(&fixture, &task_first.id).await?, task_closed_revision);
    assert_eq!(closed_events(&fixture, &task_first.id).await?, 1);
    Ok(())
}
