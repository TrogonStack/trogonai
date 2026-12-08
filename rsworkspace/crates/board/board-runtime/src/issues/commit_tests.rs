use super::*;
use crate::test_support::Server;
use board_domain::board::{AccessContext, BoardAction, Permission, Principal};

const BOARD: &str = "brd-01jd0000000000000000000060";
const OTHER: &str = "brd-01jd0000000000000000000061";

fn author() -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("author".to_owned().try_into().unwrap()),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            groups: Default::default(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
    }
}

fn new_issue(title: &str) -> NewIssue {
    NewIssue {
        tenant: Default::default(),
        title: title.into(),
        channel: "dev".parse().unwrap(),
        status: IssueStatus::Backlog,
        body: String::new(),
        labels: Default::default(),
        assignees: Default::default(),
        issue_type: None,
        milestone: None,
        fields: Default::default(),
    }
}

async fn prepared(store: &Store, caller: &Caller, id: &str, title: &str) -> (Prepared, u64) {
    let (book, at) = store.issue_book_at(BOARD).await.unwrap();
    let cmd = Mutation {
        validated_canonical: None,
        request: Request::Update {
            id: id.to_owned(),
            expected: None,
            changes: vec![IssueChange::Title(title.into())],
        },
        caller: caller.clone(),
        board: store.board_state(BOARD).await.unwrap(),
        create_id: new_issue_id(),
        now: 1,
        receipt: None,
    };
    let event = Mutation::issue_event(&book, &cmd).unwrap();
    (
        Prepared {
            event: event.ledger_event().unwrap(),
        },
        at,
    )
}

#[tokio::test]
async fn pinned_ledger_write_conflicts_only_on_the_same_subject() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let caller = author();
    for board in [BOARD, OTHER] {
        store
            .mutate_board(board, &caller, BoardAction::Create { name: "Issues".into() })
            .await
            .unwrap();
    }
    let issue = store.create_issue(BOARD, &caller, new_issue("a"), None).await.unwrap();

    let (command, at) = prepared(&store, &caller, &issue.id, "b").await;
    store
        .create_issue(OTHER, &caller, new_issue("elsewhere"), None)
        .await
        .unwrap();
    assert!(
        store.commit_at(BOARD, &command, &caller.actor(), at).await.unwrap(),
        "a write on another subject of the stream must not conflict"
    );

    let (command, at) = prepared(&store, &caller, &issue.id, "c").await;
    store
        .create_issue(BOARD, &caller, new_issue("same subject"), None)
        .await
        .unwrap();
    assert!(
        !store.commit_at(BOARD, &command, &caller.actor(), at).await.unwrap(),
        "a write on the same ledger subject must conflict"
    );
}

#[tokio::test]
async fn family_guarded_write_conflicts_with_any_board_ledger() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let caller = author();
    for board in [BOARD, OTHER] {
        store
            .mutate_board(board, &caller, BoardAction::Create { name: "Issues".into() })
            .await
            .unwrap();
    }
    let issue = store.create_issue(BOARD, &caller, new_issue("a"), None).await.unwrap();

    let family = store.issue_ledgers_last().await.unwrap();
    let (command, _) = prepared(&store, &caller, &issue.id, "b").await;
    store
        .create_issue(OTHER, &caller, new_issue("elsewhere"), None)
        .await
        .unwrap();
    assert!(
        !store
            .commit_in_family(BOARD, &command, &caller.actor(), family)
            .await
            .unwrap(),
        "a write on another board's ledger must conflict with a family guarded write"
    );

    let family = store.issue_ledgers_last().await.unwrap();
    let (command, _) = prepared(&store, &caller, &issue.id, "c").await;
    assert!(
        store
            .commit_in_family(BOARD, &command, &caller.actor(), family)
            .await
            .unwrap()
    );
}
