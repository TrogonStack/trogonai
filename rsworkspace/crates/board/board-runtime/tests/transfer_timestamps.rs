#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use std::time::Duration;

use anyhow::Result;
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    issue::{IssueStatus, NewIssue},
    thread::{Content, ThreadAction},
};
use board_runtime::{Store, access::Caller, issue_relationships::BoardCallers};

const A: &str = "brd_01jd0000000000000000000050";
const B: &str = "brd_01jd0000000000000000000051";
const FIRST: &str = "msg_01jd0000000000000000000050";
const SECOND: &str = "msg_01jd0000000000000000000051";

struct Credentials(Caller);

impl BoardCallers for Credentials {
    async fn caller(&self, _board: &str) -> Result<Option<Caller>> {
        Ok(Some(self.0.clone()))
    }
}

fn owner() -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("owner".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Manage, Permission::Post].into(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        profile: None,
        can_create_board: true,
    }
}

fn data(title: &str) -> NewIssue {
    NewIssue {
        title: title.into(),
        channel: "dev".parse().unwrap(),
        body: "history".into(),
        status: IssueStatus::Todo,
        labels: Default::default(),
        assignees: ["owner".into()].into(),
        fields: Default::default(),
        issue_type: None,
        milestone: None,
        tenant: Default::default(),
    }
}

async fn reply(store: &Store, who: &Caller, board: &str, thread: &str, id: &str, body: &str) -> Result<()> {
    store
        .write_message(
            board,
            who,
            thread,
            None,
            ThreadAction::Reply {
                no_sync: None,
                reply_to: None,
                id: id.into(),
                after: None,
                labels: Default::default(),
                content: Content {
                    markdown: body.into(),
                    ..Default::default()
                },
            },
        )
        .await?;
    Ok(())
}

async fn edit(store: &Store, who: &Caller, board: &str, thread: &str, id: &str, body: &str) -> Result<()> {
    store
        .write_message(
            board,
            who,
            thread,
            None,
            ThreadAction::Edit {
                id: id.into(),
                if_revision: Some(1),
                content: Content {
                    markdown: body.into(),
                    ..Default::default()
                },
            },
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn message_times_survive_moves_restarts_and_a_second_hop() -> Result<()> {
    let (broker_a, broker_b) = tokio::join!(common::Server::start_restartable(), common::Server::start_restartable());
    let store = Store::open(broker_a.jetstream().await)
        .await?
        .with_board_routes([(B.to_owned(), broker_b.jetstream().await)])?;
    let who = owner();
    let callers = Credentials(who.clone());
    for board in [A, B] {
        store
            .for_board(board)
            .await?
            .mutate_board(board, &who, BoardAction::Create { name: board.into() })
            .await?;
    }
    let issue = store.create_issue(A, &who, data("Timestamped"), None).await?;
    reply(&store, &who, A, &issue.thread_id, FIRST, "created").await?;
    tokio::time::sleep(Duration::from_millis(10)).await;
    edit(&store, &who, A, &issue.thread_id, FIRST, "edited on A").await?;
    let source = store.read_thread_history(A, &who, &issue.thread_id).await?;
    let created = source.messages[FIRST].created_at;
    let edited = source.messages[FIRST].edited_at;
    assert!(edited.is_some());

    store.transfer_issue(A, &callers, &issue.id, B, None, "move").await?;
    drop(store);
    let (broker_a, broker_b) = tokio::join!(broker_a.restart(), broker_b.restart());
    let restarted = Store::open(broker_b.jetstream().await)
        .await?
        .with_board_routes([(A.to_owned(), broker_a.jetstream().await)])?;
    let on_b = restarted.read_thread_history(B, &who, &issue.thread_id).await?;
    assert_eq!(on_b.messages[FIRST].created_at, created);
    assert_eq!(on_b.messages[FIRST].edited_at, edited);

    reply(&restarted, &who, B, &issue.thread_id, SECOND, "created on B").await?;
    tokio::time::sleep(Duration::from_millis(10)).await;
    edit(&restarted, &who, B, &issue.thread_id, SECOND, "edited on B").await?;
    let on_b = restarted.read_thread_history(B, &who, &issue.thread_id).await?;
    let second_created = on_b.messages[SECOND].created_at;
    let second_edited = on_b.messages[SECOND].edited_at;
    assert!(second_edited.is_some());

    restarted
        .transfer_issue(B, &callers, &issue.id, A, None, "back")
        .await?;
    drop(restarted);
    drop(broker_b);
    let broker_a = broker_a.restart().await;
    let restarted = Store::open(broker_a.jetstream().await).await?;
    let on_a = restarted.read_thread_history(A, &who, &issue.thread_id).await?;
    assert_eq!(on_a.messages[FIRST].created_at, created);
    assert_eq!(on_a.messages[FIRST].edited_at, edited);
    assert_eq!(on_a.messages[SECOND].created_at, second_created);
    assert_eq!(on_a.messages[SECOND].edited_at, second_edited);
    assert!(Store::thread_read_position(A, &on_a.cursor.0).is_ok());
    assert!(Store::thread_read_position(B, &on_a.cursor.0).is_err());
    Ok(())
}
