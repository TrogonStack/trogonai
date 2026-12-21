#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::board::{AccessContext, BoardAction, ChannelPattern, Grant, Grantee, Permission, Principal};
use board_domain::issue::{IssueStatus, NewIssue};
use board_domain::project::{ProjectHealth, ProjectLifecycle, ProjectMilestone};
use board_runtime::Store;
use board_runtime::access::Caller;
use board_runtime::issue_relationships::BoardCallers;
use board_runtime::projects::{MembershipRequest, NewHealthUpdate, NewProject};

const A: &str = "brd_0000000000000000000000000a";
const B: &str = "brd_0000000000000000000000000b";
const PROJECT: &str = "bpr_00000000000000000000000001";

#[derive(Clone)]
struct Credentials(Caller);

impl BoardCallers for Credentials {
    async fn caller(&self, _board: &str) -> anyhow::Result<Option<Caller>> {
        Ok(Some(self.0.clone()))
    }
}

fn caller(id: &str) -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person(id.to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [
                Permission::Read,
                Permission::Post,
                Permission::Manage,
                Permission::Label,
            ]
            .into(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        profile: None,
        can_create_board: true,
    }
}

fn issue(channel: &str, title: &str, status: IssueStatus) -> NewIssue {
    NewIssue {
        tenant: Default::default(),
        channel: channel.parse().unwrap(),
        title: title.into(),
        body: String::new(),
        status,
        assignees: Default::default(),
        labels: Default::default(),
        issue_type: None,
        milestone: None,
        fields: Default::default(),
    }
}

async fn grant(store: &Store, owner: &Caller, id: &str, who: &Caller, pattern: &str) -> anyhow::Result<()> {
    store
        .mutate_board(
            A,
            owner,
            BoardAction::Grant(Grant {
                id: id.into(),
                pattern: ChannelPattern::Exact(pattern.parse()?),
                grantee: Grantee::Individual(who.access.principal.clone()),
                permissions: if owner.actor() == who.actor() {
                    owner.access.role_cap.clone()
                } else {
                    [Permission::Read].into()
                },
            }),
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn project_progress_is_permission_filtered_durable_and_independent_of_lifecycle() -> anyhow::Result<()> {
    let broker = common::Server::start_restartable().await;
    let store = Store::open(broker.jetstream().await).await?.with_tenant_id("tenant-a");
    let owner = caller("owner");
    let observer = caller("observer");
    let owner_credentials = Credentials(owner.clone());
    let observer_credentials = Credentials(observer.clone());
    let malformed = PROJECT.replacen("bpr_", "bpr-", 1);
    let error = store
        .get_project(&owner_credentials, &owner, &malformed)
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<board_domain::project::ProjectError>(),
        Some(&board_domain::project::ProjectError::Invalid("project id"))
    );
    for board in [A, B] {
        store
            .mutate_board(board, &owner, BoardAction::Create { name: board.into() })
            .await?;
    }
    grant(&store, &owner, "owner-eng", &owner, "eng").await?;
    grant(&store, &owner, "observer-eng", &observer, "eng").await?;

    let first = store
        .create_issue(A, &owner, issue("eng", "Visible done", IssueStatus::InProgress), None)
        .await?;
    let done = store
        .update_issue(
            A,
            &owner,
            &first.id,
            Some(first.revision),
            vec![board_domain::issue::IssueChange::Status(IssueStatus::Done)],
            None,
        )
        .await?;
    let working = store
        .create_issue(
            B,
            &owner,
            issue("private", "Hidden working", IssueStatus::InProgress),
            None,
        )
        .await?;
    let deferred = store
        .create_issue(
            B,
            &owner,
            issue("private", "Hidden not planned", IssueStatus::Todo),
            None,
        )
        .await?;
    let not_planned = store
        .update_issue(
            B,
            &owner,
            &deferred.id,
            Some(deferred.revision),
            vec![board_domain::issue::IssueChange::Status(IssueStatus::NotPlanned)],
            None,
        )
        .await?;
    let repeat = store
        .create_issue(B, &owner, issue("private", "Hidden duplicate", IssueStatus::Todo), None)
        .await?;
    let duplicate = store
        .update_issue(
            B,
            &owner,
            &repeat.id,
            Some(repeat.revision),
            vec![board_domain::issue::IssueChange::Status(IssueStatus::Duplicate {
                canonical: working.id.clone(),
            })],
            None,
        )
        .await?;

    let project = store
        .create_project(
            &owner_credentials,
            &owner,
            NewProject {
                id: Some(PROJECT.into()),
                home_board_id: A.into(),
                name: "Billing reliability".into(),
                outcome: "Duplicate invoices stop before they reach customers.".into(),
                lead_id: "owner".into(),
                start_date: Some("2026-12-01".into()),
                target_date: Some("2026-12-31".into()),
            },
        )
        .await?;
    assert_eq!(project.project.revision, 1);
    assert!(project.can_edit);

    let linked = store
        .link_project_issues(
            &owner_credentials,
            &owner,
            PROJECT,
            project.project.revision,
            vec![
                MembershipRequest {
                    board_id: A.into(),
                    issue_id: done.id.clone(),
                    planned_start_date: Some("2026-12-02".into()),
                    planned_target_date: Some("2026-12-03".into()),
                },
                MembershipRequest {
                    board_id: B.into(),
                    issue_id: working.id.clone(),
                    planned_start_date: None,
                    planned_target_date: None,
                },
                MembershipRequest {
                    board_id: B.into(),
                    issue_id: not_planned.id.clone(),
                    planned_start_date: None,
                    planned_target_date: None,
                },
                MembershipRequest {
                    board_id: B.into(),
                    issue_id: duplicate.id.clone(),
                    planned_start_date: None,
                    planned_target_date: None,
                },
            ],
        )
        .await?;
    assert_eq!(linked.members.len(), 4);
    assert_eq!(linked.progress.visible_members, 4);
    assert_eq!(linked.progress.eligible_members, 2);
    assert_eq!(linked.progress.completed_members, 1);
    assert_eq!(linked.progress.percent_completed, Some(50));
    assert_eq!(linked.progress.calculation_scope, "visible_members".to_owned());

    let replay = store
        .link_project_issues(
            &owner_credentials,
            &owner,
            PROJECT,
            linked.project.revision,
            vec![MembershipRequest {
                board_id: A.into(),
                issue_id: done.id.clone(),
                planned_start_date: Some("2026-12-02".into()),
                planned_target_date: Some("2026-12-03".into()),
            }],
        )
        .await?;
    assert_eq!(replay.project.revision, linked.project.revision);
    assert_eq!(replay.members.len(), 4);

    let health = store
        .post_project_health(
            &owner_credentials,
            &owner,
            PROJECT,
            replay.project.revision,
            NewHealthUpdate {
                id: "health-1".into(),
                health: ProjectHealth::AtRisk,
                explanation: "Vendor delivery is late.".into(),
                occurred_on: "2026-12-10".into(),
            },
        )
        .await?;
    assert_eq!(health.project.health_updates.len(), 1);
    assert_eq!(
        health.project.latest_health_update().unwrap().health,
        ProjectHealth::AtRisk
    );

    let milestone = store
        .save_project_milestone(
            &owner_credentials,
            &owner,
            PROJECT,
            health.project.revision,
            ProjectMilestone {
                id: "milestone-1".into(),
                name: "Rollout".into(),
                date: "2026-12-20".into(),
                position: 0,
            },
        )
        .await?;
    assert_eq!(milestone.project.milestones.len(), 1);
    let invalid = store
        .save_project_milestone(
            &owner_credentials,
            &owner,
            PROJECT,
            milestone.project.revision,
            ProjectMilestone {
                id: "milestone-2".into(),
                name: "Too late".into(),
                date: "2027-01-01".into(),
                position: 1,
            },
        )
        .await;
    assert!(invalid.is_err());
    let after_invalid = store.get_project(&owner_credentials, &owner, PROJECT).await?;
    assert_eq!(after_invalid.project.revision, milestone.project.revision);
    assert_eq!(after_invalid.project.milestones, milestone.project.milestones);

    let completed = store
        .set_project_lifecycle(
            &owner_credentials,
            &owner,
            PROJECT,
            after_invalid.project.revision,
            ProjectLifecycle::Completed,
        )
        .await?;
    assert_eq!(completed.project.lifecycle, ProjectLifecycle::Completed);

    let observer_view = store.get_project(&observer_credentials, &observer, PROJECT).await?;
    assert!(!observer_view.can_edit);
    assert_eq!(observer_view.members.len(), 1);
    assert_eq!(observer_view.project.memberships.len(), 1);
    assert_eq!(
        observer_view.project.memberships.values().next().unwrap().issue_id,
        done.id
    );
    assert_eq!(observer_view.members[0].issue_id, done.id);
    assert_eq!(observer_view.progress.visible_members, 1);
    assert_eq!(observer_view.progress.eligible_members, 1);
    assert_eq!(observer_view.progress.completed_members, 1);
    assert_eq!(observer_view.progress.percent_completed, Some(100));
    assert_eq!(observer_view.project.health_updates.len(), 1);
    assert_eq!(observer_view.project.milestones.len(), 1);

    let reopened = store
        .update_issue(
            A,
            &owner,
            &done.id,
            Some(done.revision),
            vec![board_domain::issue::IssueChange::Status(IssueStatus::InProgress)],
            None,
        )
        .await?;
    assert_eq!(reopened.data.status, IssueStatus::InProgress);
    let after_reopen = store.get_project(&owner_credentials, &owner, PROJECT).await?;
    assert_eq!(after_reopen.progress.completed_members, 0);
    assert_eq!(after_reopen.progress.eligible_members, 2);
    assert_eq!(after_reopen.progress.percent_completed, Some(0));
    assert_eq!(after_reopen.project.lifecycle, ProjectLifecycle::Completed);
    assert_eq!(after_reopen.project.health_updates, completed.project.health_updates);
    assert_eq!(after_reopen.project.milestones, completed.project.milestones);

    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?.with_tenant_id("tenant-a");
    let rebuilt = store.get_project(&owner_credentials, &owner, PROJECT).await?;
    assert_eq!(rebuilt.project, after_reopen.project);
    assert_eq!(rebuilt.progress, after_reopen.progress);
    assert_eq!(rebuilt.members, after_reopen.members);

    let isolated = Store::open(broker.jetstream().await).await?.with_tenant_id("tenant-b");
    assert!(isolated.list_projects(&owner_credentials, &owner).await?.is_empty());
    assert!(isolated.get_project(&owner_credentials, &owner, PROJECT).await.is_err());

    let other_broker = common::Server::start_dedicated().await;
    let other = Store::open(other_broker.jetstream().await)
        .await?
        .with_tenant_id("tenant-b");
    other
        .mutate_board(
            B,
            &owner,
            BoardAction::Create {
                name: "Other tenant".into(),
            },
        )
        .await?;
    let other_issue = other
        .create_issue(B, &owner, issue("eng", "Other tenant issue", IssueStatus::Todo), None)
        .await?;
    assert!(
        store
            .link_project_issues(
                &owner_credentials,
                &owner,
                PROJECT,
                rebuilt.project.revision,
                vec![MembershipRequest {
                    board_id: B.into(),
                    issue_id: other_issue.id,
                    planned_start_date: None,
                    planned_target_date: None,
                }],
            )
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn create_rejects_an_inverted_timeline_without_persisting_a_project() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller("owner");
    let credentials = Credentials(owner.clone());
    store
        .mutate_board(A, &owner, BoardAction::Create { name: "Board".into() })
        .await?;
    assert!(
        store
            .create_project(
                &credentials,
                &owner,
                NewProject {
                    id: Some(PROJECT.into()),
                    home_board_id: A.into(),
                    name: "Billing reliability".into(),
                    outcome: "Reliable billing".into(),
                    lead_id: "owner".into(),
                    start_date: Some("2026-12-31".into()),
                    target_date: Some("2026-12-01".into()),
                },
            )
            .await
            .is_err()
    );
    assert!(store.list_projects(&credentials, &owner).await?.is_empty());
    Ok(())
}
