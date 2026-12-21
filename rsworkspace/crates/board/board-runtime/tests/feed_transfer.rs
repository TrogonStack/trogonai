#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use anyhow::Result;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    issue::{IssueChange, IssueStatus, NewIssue},
};
use board_runtime::{
    Store,
    access::Caller,
    feed::{Cursor, EventFilter, Feed, FeedEvent, FeedPage, FeedPayload},
    issue_relationships::BoardCallers,
};

const A: &str = "brd_01jd0000000000000000000060";
const B: &str = "brd_01jd0000000000000000000061";
const C: &str = "brd_01jd0000000000000000000062";

struct Credentials(Caller, Option<&'static str>);

impl BoardCallers for Credentials {
    async fn caller(&self, board: &str) -> Result<Option<Caller>> {
        Ok(self.1.is_none_or(|only| board == only).then(|| self.0.clone()))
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

async fn create_board(store: &Store, board: &str, who: &Caller) -> Result<()> {
    store
        .mutate_board(board, who, BoardAction::Create { name: board.into() })
        .await?;
    Ok(())
}

async fn read(
    store: &Store,
    board: &str,
    who: &Caller,
    callers: &Credentials,
    issue: &str,
    kinds: &[&str],
) -> Result<Vec<FeedEvent>> {
    Feed::new(store)
        .read_scoped(
            board,
            &who.access,
            FeedPage {
                after: None,
                limit: 100,
            },
            &EventFilter {
                thread: board_domain::board::issue_thread_id(issue),
                kinds: kinds.iter().map(|kind| (*kind).to_owned()).collect(),
                ..Default::default()
            },
            || async { Ok(who.access.clone()) },
            Some(callers),
        )
        .await
}

fn issue_kinds(events: &[FeedEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match &event.event {
            FeedPayload::Issue { kind, .. } => Some(kind.as_str()),
            _ => None,
        })
        .collect()
}

fn assert_cursor_board(cursor: &Cursor, board: &str) {
    let decoded = String::from_utf8(URL_SAFE_NO_PAD.decode(&cursor.0).unwrap()).unwrap();
    assert!(decoded.starts_with(&format!("1:{board}:")), "{decoded}");
}

#[tokio::test]
async fn independent_store_history_survives_source_loss_and_second_move() -> Result<()> {
    let source_server = common::Server::start_dedicated().await;
    let middle_server = common::Server::start_dedicated().await;
    let destination_server = common::Server::start().await;
    let middle_js = middle_server.jetstream().await;
    let destination_js = destination_server.jetstream().await;
    let source = Store::open(source_server.jetstream().await)
        .await?
        .with_board_routes([(B.to_owned(), middle_js.clone())])?;
    let who = owner();
    let callers = Credentials(who.clone(), None);
    Box::pin(create_board(&source, A, &who)).await?;
    Box::pin(create_board(source.for_board(B).await?, B, &who)).await?;

    let issue = Box::pin(source.create_issue(A, &who, data("Original"), None)).await?;
    source
        .update_issue(
            A,
            &who,
            &issue.id,
            Some(issue.revision),
            vec![IssueChange::Status(IssueStatus::InProgress)],
            None,
        )
        .await?;
    let edited = source
        .update_issue(
            A,
            &who,
            &issue.id,
            Some(issue.revision + 1),
            vec![IssueChange::Title("Revised".into())],
            None,
        )
        .await?;
    let receipt = source
        .transfer_issue(A, &callers, &issue.id, B, Some(edited.revision), "first move")
        .await?;
    assert_eq!(
        source
            .transfer_issue(A, &callers, &issue.id, B, Some(edited.revision), "first move")
            .await?,
        receipt
    );
    let source_audit = Box::pin(read(&source, A, &who, &callers, &issue.id, &[])).await?;
    assert_eq!(issue_kinds(&source_audit), ["issue.transferred_out"]);
    assert_cursor_board(&source_audit[0].cursor, A);
    let source_only = Credentials(who.clone(), Some(A));
    assert!(
        Box::pin(read(&source, A, &who, &source_only, &issue.id, &[]))
            .await?
            .is_empty()
    );
    let source_address = source_server.address();
    drop(source);
    drop(source_server);
    assert!(!common::accepts_connections(&source_address).await);

    let middle = Store::open(middle_js)
        .await?
        .with_board_routes([(C.to_owned(), destination_js.clone())])?;
    let first_hop = Box::pin(read(&middle, B, &who, &callers, &issue.id, &[])).await?;
    assert_eq!(
        issue_kinds(&first_hop),
        [
            "issue.created",
            "issue.status_changed",
            "issue.updated",
            "issue.transferred_in"
        ]
    );
    let actor = who.actor();
    assert!(
        first_hop
            .iter()
            .all(|event| event.actor.as_deref() == Some(actor.as_str()))
    );
    let created_only = Box::pin(read(&middle, B, &who, &callers, &issue.id, &["issue.created"])).await?;
    assert_eq!(created_only.len(), 1);
    assert_cursor_board(&created_only[0].cursor, B);

    Box::pin(create_board(middle.for_board(C).await?, C, &who)).await?;
    let second = middle
        .transfer_issue(B, &callers, &issue.id, C, Some(receipt.revision), "second move")
        .await?;
    assert_eq!(
        middle
            .transfer_issue(B, &callers, &issue.id, C, Some(receipt.revision), "second move")
            .await?,
        second
    );
    let middle_audit = Box::pin(read(&middle, B, &who, &callers, &issue.id, &[])).await?;
    assert_eq!(issue_kinds(&middle_audit), ["issue.transferred_out"]);
    assert_cursor_board(&middle_audit[0].cursor, B);
    let middle_only = Credentials(who.clone(), Some(B));
    assert!(
        Box::pin(read(&middle, B, &who, &middle_only, &issue.id, &[]))
            .await?
            .is_empty()
    );
    let middle_address = middle_server.address();
    drop(middle);
    drop(middle_server);
    assert!(!common::accepts_connections(&middle_address).await);

    let destination = Store::open(destination_js).await?;
    let history = Box::pin(read(&destination, C, &who, &callers, &issue.id, &[])).await?;
    assert_eq!(
        issue_kinds(&history),
        [
            "issue.created",
            "issue.status_changed",
            "issue.updated",
            "issue.transferred_in",
            "issue.transferred_in"
        ]
    );
    assert_eq!(
        issue_kinds(&Box::pin(read(&destination, C, &who, &callers, &issue.id, &["issue.created"])).await?).len(),
        1
    );
    let created = history
        .iter()
        .find(|event| matches!(&event.event, FeedPayload::Issue { kind, .. } if kind == "issue.created"))
        .unwrap();
    let after_first = Box::pin(Feed::new(&destination).read_scoped(
        C,
        &who.access,
        FeedPage {
            after: Some(&created.cursor),
            limit: 100,
        },
        &EventFilter {
            thread: Some(issue.thread_id.clone()),
            ..Default::default()
        },
        || async { Ok(who.access.clone()) },
        Some(&callers),
    ))
    .await?;
    assert_eq!(
        issue_kinds(&after_first),
        [
            "issue.status_changed",
            "issue.updated",
            "issue.transferred_in",
            "issue.transferred_in"
        ]
    );
    assert_cursor_board(&after_first[0].cursor, C);
    Ok(())
}

#[tokio::test]
async fn same_store_history_is_not_double_emitted_and_cursors_stay_local() -> Result<()> {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let who = owner();
    let callers = Credentials(who.clone(), None);
    for board in [A, B, C] {
        create_board(&store, board, &who).await?;
    }
    let issue = store.create_issue(A, &who, data("Original"), None).await?;
    store
        .update_issue(
            A,
            &who,
            &issue.id,
            Some(issue.revision),
            vec![IssueChange::Status(IssueStatus::InProgress)],
            None,
        )
        .await?;
    let receipt = store
        .transfer_issue(A, &callers, &issue.id, B, Some(2), "first move")
        .await?;
    let first_hop = read(&store, B, &who, &callers, &issue.id, &[]).await?;
    assert_eq!(
        issue_kinds(&first_hop),
        ["issue.created", "issue.status_changed", "issue.transferred_in"]
    );
    let source_audit = read(&store, A, &who, &callers, &issue.id, &[]).await?;
    assert_eq!(issue_kinds(&source_audit), ["issue.transferred_out"]);
    assert_cursor_board(&source_audit[0].cursor, A);
    let source_only = Credentials(who.clone(), Some(A));
    assert!(read(&store, A, &who, &source_only, &issue.id, &[]).await?.is_empty());

    let second = store
        .transfer_issue(B, &callers, &issue.id, C, Some(receipt.revision), "second move")
        .await?;
    assert_eq!(second.destination.number, 1);
    let history = read(&store, C, &who, &callers, &issue.id, &[]).await?;
    assert_eq!(
        issue_kinds(&history),
        [
            "issue.created",
            "issue.status_changed",
            "issue.transferred_in",
            "issue.transferred_in"
        ]
    );
    let created = read(&store, C, &who, &callers, &issue.id, &["issue.created"]).await?;
    assert_eq!(created.len(), 1);
    assert_cursor_board(&created[0].cursor, C);
    let created_cursor = &history
        .iter()
        .find(|event| matches!(&event.event, FeedPayload::Issue { kind, .. } if kind == "issue.created"))
        .unwrap()
        .cursor;
    let after = Feed::new(&store)
        .read_scoped(
            C,
            &who.access,
            FeedPage {
                after: Some(created_cursor),
                limit: 100,
            },
            &EventFilter {
                thread: Some(issue.thread_id.clone()),
                ..Default::default()
            },
            || async { Ok(who.access.clone()) },
            Some(&callers),
        )
        .await?;
    assert_eq!(issue_kinds(&after), issue_kinds(&history)[1..]);
    Ok(())
}
