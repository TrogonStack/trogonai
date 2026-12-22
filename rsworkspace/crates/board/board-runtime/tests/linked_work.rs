#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use anyhow::Result;
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    issue::{Issue, IssueChange, IssueStatus, NewIssue},
    task::TaskCommand,
    thread::{Content, ThreadAction, ThreadCommand},
};
use board_runtime::{
    Store,
    access::Caller,
    issues::work::{LinkRequest, WorkKind, WorkState},
    tasks::TaskQueue,
};

const BOARD: &str = "brd_01jd0000000000000000000000";
const TASK: &str = "tsk_01jd0000000000000000000001";
const THREAD: &str = "thr_01jd0000000000000000000001";

fn caller(workload: bool) -> Caller {
    let id = "holder".to_owned().try_into().unwrap();
    Caller {
        access: AccessContext {
            github: None,
            principal: if workload {
                Principal::Workload(id)
            } else {
                Principal::Person(id)
            },
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            groups: Default::default(),
            delegated_cap: None,
        },
        profile: None,
        profile_details: None,
        credential_until: None,
        can_create_board: true,
    }
}
async fn setup(store: &Store, owner: &Caller) -> Result<Issue> {
    store
        .mutate_board(
            BOARD,
            owner,
            BoardAction::Create {
                name: "Native work".into(),
            },
        )
        .await?;
    let issue = store
        .create_issue(
            BOARD,
            owner,
            NewIssue {
                channel: "eng".parse()?,
                title: "Ship change".into(),
                body: String::new(),
                status: IssueStatus::Todo,
                assignees: Default::default(),
                labels: Default::default(),
                fields: Default::default(),
                issue_type: None,
                milestone: None,
                tenant: Default::default(),
            },
            None,
        )
        .await?;
    create_task(store, owner, THREAD).await?;
    Ok(issue)
}

async fn create_task(store: &Store, owner: &Caller, id: &str) -> Result<()> {
    store
        .write_message(
            BOARD,
            owner,
            id,
            None,
            ThreadAction::CreateTask {
                channel: "eng".into(),
                content: Content {
                    markdown: "Make change".into(),
                    ..Default::default()
                },
                labels: Default::default(),
                needs: Default::default(),
                assignee: Some(owner.actor()),
            },
        )
        .await?;
    Ok(())
}
fn task(cmd: TaskCommand, now_ms: u64) -> ThreadAction {
    ThreadAction::Task { command: cmd, now_ms }
}

#[tokio::test]
async fn issue_work_rejects_the_task_discussion_id() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller(false);
    let issue = setup(&store, &owner).await?;
    let error = store
        .link_issue_work(
            BOARD,
            &owner,
            LinkRequest {
                issue_id: &issue.id,
                task_id: THREAD,
                kind: WorkKind::Execution,
                closes_issue: true,
                if_revision: issue.revision,
            },
            async |_, _, _| Ok(caller(false)),
        )
        .await
        .unwrap_err();
    assert!(error.is::<board_runtime::InvalidRequestError>());
    assert!(store.list_issue_work(BOARD, &owner, &issue.id).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn manual_close_supersedes_the_link_and_a_late_task_can_still_complete() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller(false);
    let issue = setup(&store, &owner).await?;
    let link = store
        .link_issue_work(
            BOARD,
            &owner,
            LinkRequest {
                issue_id: &issue.id,
                task_id: TASK,
                kind: WorkKind::Execution,
                closes_issue: true,
                if_revision: issue.revision,
            },
            async |_, _, _| Ok(caller(false)),
        )
        .await?;
    write(&store, &owner, TaskCommand::Claim { lease_ms: 60000 }, "claim").await?;
    store
        .update_issue(
            BOARD,
            &owner,
            &issue.id,
            Some(link.issue_revision),
            vec![IssueChange::Status(IssueStatus::NotPlanned)],
            None,
        )
        .await?;
    write(&store, &owner, TaskCommand::Complete { epoch: 1 }, "finish").await?;
    assert_eq!(
        store.list_issue_work(BOARD, &owner, &issue.id).await?[0].state,
        WorkState::Superseded
    );
    assert!(
        store
            .read_thread(BOARD, &owner, THREAD)
            .await?
            .task()
            .is_some_and(|task| task.status().is_completed())
    );
    assert_eq!(
        store.get_issue(BOARD, &owner, &issue.id).await?.data.status,
        IssueStatus::NotPlanned
    );
    Ok(())
}
async fn write(store: &Store, owner: &Caller, cmd: TaskCommand, key: &str) -> Result<()> {
    store
        .write_message(BOARD, owner, THREAD, Some(key.into()), task(cmd, 0))
        .await?;
    Ok(())
}

#[tokio::test]
async fn review_close_and_execution_success_require_the_right_fenced_actor_and_opt_in() -> Result<()> {
    for (kind, closes, finish, wanted, status) in [
        (
            WorkKind::Execution,
            false,
            TaskCommand::Complete { epoch: 1 },
            WorkState::Completed,
            IssueStatus::Todo,
        ),
        (
            WorkKind::Execution,
            true,
            TaskCommand::Complete { epoch: 1 },
            WorkState::Completed,
            IssueStatus::Done,
        ),
        (
            WorkKind::Review,
            true,
            TaskCommand::FinishReview {
                epoch: 1,
                accepted: false,
            },
            WorkState::Closed,
            IssueStatus::InProgress,
        ),
        (
            WorkKind::Review,
            true,
            TaskCommand::FinishReview {
                epoch: 1,
                accepted: true,
            },
            WorkState::Accepted,
            IssueStatus::Done,
        ),
        (
            WorkKind::Execution,
            true,
            TaskCommand::Fail {
                epoch: 1,
                reason: "tests failed".into(),
            },
            WorkState::Failed,
            IssueStatus::Todo,
        ),
    ] {
        let broker = common::Server::start().await;
        let store = Store::open(broker.jetstream().await).await?;
        let owner = caller(false);
        let issue = setup(&store, &owner).await?;
        let request = LinkRequest {
            issue_id: &issue.id,
            task_id: TASK,
            kind,
            closes_issue: closes,
            if_revision: issue.revision,
        };
        assert!(
            store
                .link_issue_work(
                    BOARD,
                    &owner,
                    LinkRequest {
                        if_revision: 0,
                        ..request
                    },
                    async |_, _, _| Ok(caller(false))
                )
                .await
                .is_err()
        );
        let linked = store
            .link_issue_work(BOARD, &owner, request, async |_, _, _| Ok(caller(false)))
            .await?;
        assert_eq!(linked.issue_revision, 2);
        assert_eq!(
            store
                .link_issue_work(BOARD, &owner, request, async |_, _, _| Ok(caller(false)))
                .await?,
            linked
        );
        let other_kind = caller(true);
        store
            .mutate_board(
                BOARD,
                &owner,
                BoardAction::Grant(board_domain::board::Grant {
                    id: "workload".into(),
                    pattern: "*".to_owned().try_into()?,
                    grantee: board_domain::board::Grantee::Individual(other_kind.access.principal.clone()),
                    permissions: [Permission::Read, Permission::Post, Permission::Manage].into(),
                }),
            )
            .await?;
        assert!(
            write(
                &store,
                &other_kind,
                TaskCommand::Claim { lease_ms: 60000 },
                "wrong-kind-claim"
            )
            .await
            .is_err()
        );
        if kind == WorkKind::Review {
            assert_eq!(
                store.get_issue(BOARD, &owner, "1").await?.data.status,
                IssueStatus::InReview
            );
        }
        write(&store, &owner, TaskCommand::Claim { lease_ms: 60000 }, "claim").await?;
        let prior = store.get_issue(BOARD, &owner, "1").await?;
        assert!(
            write(&store, &other_kind, finish.clone(), "wrong-kind-finish")
                .await
                .is_err()
        );
        assert!(
            write(&store, &owner, TaskCommand::Complete { epoch: 2 }, "stale")
                .await
                .is_err()
        );
        assert_eq!(store.get_issue(BOARD, &owner, "1").await?, prior);
        if kind == WorkKind::Review {
            assert!(
                write(&store, &owner, TaskCommand::Complete { epoch: 1 }, "plain-complete")
                    .await
                    .is_err()
            );
        }
        write(&store, &owner, finish.clone(), "finish").await?;
        assert!(write(&store, &other_kind, finish.clone(), "finish").await.is_err());
        write(&store, &owner, finish, "finish").await?;
        assert_eq!(store.get_issue(BOARD, &owner, "1").await?.data.status, status);
        let linked = store.list_issue_work(BOARD, &owner, "1").await?;
        assert_eq!(linked[0].state, wanted);
        assert_eq!(linked[0].issue_revision, 3);
        let events = board_runtime::feed::Feed::new(&store)
            .read(
                BOARD,
                &owner.access,
                None,
                &board_runtime::feed::EventFilter {
                    kinds: ["issue.status_changed".into()].into(),
                    thread: Some(issue.thread_id.clone()),
                    ..Default::default()
                },
                20,
            )
            .await?;
        let transitions: Vec<_> = events
            .into_iter()
            .map(|event| {
                let board_runtime::feed::FeedPayload::Issue {
                    revision,
                    status_change: Some(change),
                    ..
                } = event.event
                else {
                    panic!("status subscription requires a captured change")
                };
                (revision, change.to.id)
            })
            .collect();
        let terminal = transitions
            .iter()
            .filter(|(revision, _)| *revision == 3)
            .collect::<Vec<_>>();
        if prior.data.status == status {
            assert!(terminal.is_empty());
        } else {
            assert_eq!(
                terminal,
                [&(3, board_domain::issue_status::StatusDescriptor::from(&status).id)]
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn task_reactor_recovers_terminal_evidence_after_real_restart_and_never_applies_a_stale_lease() -> Result<()> {
    let broker = common::Server::start_restartable().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller(false);
    let issue = setup(&store, &owner).await?;
    let linked = store
        .link_issue_work(
            BOARD,
            &owner,
            LinkRequest {
                issue_id: &issue.id,
                task_id: TASK,
                kind: WorkKind::Execution,
                closes_issue: true,
                if_revision: 1,
            },
            async |_, _, _| Ok(caller(false)),
        )
        .await?;
    let command = |cmd, at| ThreadCommand {
        thread_id: THREAD.into(),
        actor: "holder".into(),
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        idempotency_key: None,
        action: task(cmd, at),
    };
    store
        .thread(BOARD, &command(TaskCommand::Claim { lease_ms: 10 }, 10))
        .await?;
    assert!(
        store
            .thread(BOARD, &command(TaskCommand::Complete { epoch: 1 }, 20))
            .await
            .is_err()
    );
    store
        .thread(BOARD, &command(TaskCommand::Expire { epoch: 1 }, 20))
        .await?;
    store
        .thread(BOARD, &command(TaskCommand::Claim { lease_ms: 1000 }, 21))
        .await?;
    assert!(
        store
            .thread(BOARD, &command(TaskCommand::Complete { epoch: 1 }, 22))
            .await
            .is_err()
    );
    // Simulate a process stopping after the authorized task journal append but before the issue write.
    store
        .thread(BOARD, &command(TaskCommand::Complete { epoch: 2 }, 23))
        .await?;
    assert_eq!(
        store.get_issue(BOARD, &owner, "1").await?.revision,
        linked.issue_revision
    );
    drop(store);
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = TaskQueue::open(&store).await?;
    queue.tick_tenant().await?;
    let done = store.get_issue(BOARD, &owner, "1").await?;
    assert_eq!(done.data.status, IssueStatus::Done);
    assert_eq!(done.workflow_step_id.as_ref().map(|id| id.as_str()), Some("wfs_done"));
    assert_eq!(done.revision, linked.issue_revision + 1);
    assert_eq!(
        store.list_issue_work(BOARD, &owner, "1").await?[0].completed_epoch,
        Some(2)
    );
    queue.tick_tenant().await?;
    assert_eq!(store.get_issue(BOARD, &owner, "1").await?, done);
    store
        .update_issue(
            BOARD,
            &owner,
            "1",
            Some(done.revision),
            vec![IssueChange::Status(IssueStatus::Backlog)],
            None,
        )
        .await?;
    queue.tick_tenant().await?;
    assert!(store.get_issue(BOARD, &owner, "1").await?.is_open());
    Ok(())
}

#[path = "linked_work/outputs_tests.rs"]
mod outputs_tests;

#[path = "linked_work/race_tests.rs"]
mod race_tests;
