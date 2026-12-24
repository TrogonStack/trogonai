#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use anyhow::Result;
use board_domain::board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal};
use board_domain::insights::UtcDateRange;
use board_domain::issue::{IssueChange, IssueStatus, NewIssue};
use board_runtime::Store;
use board_runtime::access::Caller;

const A: &str = "brd_01jd0000000000000000000100";

fn caller(id: &str, permissions: impl IntoIterator<Item = Permission>) -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person(id.to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: permissions.into_iter().collect(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        profile: None,
        can_create_board: true,
    }
}

fn owner() -> Caller {
    caller(
        "owner",
        [
            Permission::Read,
            Permission::Manage,
            Permission::Post,
            Permission::Label,
        ],
    )
}

fn data(channel: &str, title: &str, status: IssueStatus) -> NewIssue {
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

async fn create(
    store: &Store,
    who: &Caller,
    channel: &str,
    title: &str,
    status: IssueStatus,
) -> Result<board_domain::issue::Issue> {
    store.create_issue(A, who, data(channel, title, status), None).await
}

async fn move_to(
    store: &Store,
    who: &Caller,
    issue: &board_domain::issue::Issue,
    status: IssueStatus,
) -> Result<board_domain::issue::Issue> {
    store
        .update_issue(
            A,
            who,
            &issue.id,
            Some(issue.revision),
            vec![IssueChange::Status(status)],
            None,
        )
        .await
}

fn range() -> UtcDateRange {
    UtcDateRange::parse("2020-01-01", "2999-01-01").unwrap()
}

#[tokio::test]
async fn insights_rebuild_real_history_for_current_permissions_and_survive_restart() -> Result<()> {
    let broker = common::Server::start_restartable().await;
    let mut store = Store::open(broker.jetstream().await).await?;
    let owner = owner();
    let reader = caller("reader", [Permission::Read]);
    store
        .mutate_board(
            A,
            &owner,
            BoardAction::Create {
                name: "Insights".into(),
            },
        )
        .await?;
    store
        .mutate_board(
            A,
            &owner,
            BoardAction::Grant(Grant {
                id: "owner-public".into(),
                pattern: "public".to_owned().try_into()?,
                grantee: Grantee::Individual(owner.access.principal.clone()),
                permissions: owner.access.role_cap.clone(),
            }),
        )
        .await?;

    store
        .mutate_board(
            A,
            &owner,
            BoardAction::Grant(Grant {
                id: "reader-public".into(),
                pattern: "public".to_owned().try_into()?,
                grantee: Grantee::Individual(reader.access.principal.clone()),
                permissions: [Permission::Read].into(),
            }),
        )
        .await?;

    let public = create(&store, &owner, "public", "Public completion", IssueStatus::InProgress).await?;
    let public = move_to(&store, &owner, &public, IssueStatus::Done).await?;
    let public = move_to(&store, &owner, &public, IssueStatus::InProgress).await?;
    let public = move_to(&store, &owner, &public, IssueStatus::Done).await?;
    let missing = create(&store, &owner, "public", "Missing start", IssueStatus::Backlog).await?;
    let missing = move_to(&store, &owner, &missing, IssueStatus::Done).await?;
    let private = create(&store, &owner, "secret", "Private completion", IssueStatus::InProgress).await?;
    let private = move_to(&store, &owner, &private, IssueStatus::Done).await?;

    let before = store.board_insights(A, &owner, range()).await?;
    assert_eq!(before.report.throughput, 3);
    assert_eq!(before.report.eligible_sample_size, 2);
    assert_eq!(before.report.excluded.missing_start, 1);
    assert!(before.complete);
    assert!(before.last_processed_event_at_ms.is_some());
    assert_eq!(
        before
            .report
            .issues
            .iter()
            .filter(|issue| issue.id == public.id)
            .count(),
        1
    );
    assert!(
        before
            .report
            .issues
            .iter()
            .find(|issue| issue.id == public.id)
            .unwrap()
            .cycle_time_ms
            .is_some()
    );
    assert_eq!(
        before
            .report
            .issues
            .iter()
            .find(|issue| issue.id == missing.id)
            .unwrap()
            .exclusion,
        Some(board_domain::insights::Exclusion::MissingStart)
    );

    let reader_before = store.board_insights(A, &reader, range()).await?;
    assert_eq!(reader_before.report.throughput, 2);
    assert_eq!(reader_before.report.eligible_sample_size, 1);
    assert!(reader_before.report.issues.iter().all(|issue| issue.id != private.id));
    assert!(
        reader_before
            .report
            .issues
            .iter()
            .all(|issue| issue.title != "Private completion")
    );

    assert_eq!(store.board_insights(A, &owner, range()).await?, before);
    drop(store);
    let broker = broker.restart().await;
    store = Store::open(broker.jetstream().await).await?;
    assert_eq!(store.board_insights(A, &owner, range()).await?, before);

    store
        .mutate_board(
            A,
            &owner,
            BoardAction::Revoke {
                grant_id: "reader-public".into(),
            },
        )
        .await?;
    let revoked = store.board_insights(A, &reader, range()).await?;
    assert_eq!(revoked.report.throughput, 0);
    assert!(revoked.report.issues.is_empty());
    assert_eq!(revoked.last_processed_event_at_ms, None);
    Ok(())
}
