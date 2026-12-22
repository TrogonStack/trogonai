use super::*;
use crate::test_support::Server;
use board_domain::board::{AccessContext, BoardAction, Permission, Principal};

const BOARD: &str = "brd_01jd0000000000000000000060";
const OTHER: &str = "brd_01jd0000000000000000000061";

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
        root_attempt: None,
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

#[tokio::test]
async fn durable_creation_resumes_after_the_ledger_append() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let caller = author();
    store
        .mutate_board(BOARD, &caller, BoardAction::Create { name: "Issues".into() })
        .await
        .unwrap();
    let key = "resume";
    let error = admission::TEST_STOP_AFTER_CREATE
        .scope(
            (),
            store.create_issue(BOARD, &caller, new_issue("recovered"), Some(key)),
        )
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "stopped after issue creation");
    let id = store
        .issue_book(BOARD)
        .await
        .unwrap()
        .issues
        .into_keys()
        .next()
        .unwrap();
    let root = board_domain::board::issue_thread_id(&id).unwrap();
    assert!(store.thread_state(BOARD, &root).await.unwrap().messages.is_empty());
    let resumed = Store::open(server.jetstream().await).await.unwrap();
    let retry = resumed.create_issue(BOARD, &caller, new_issue("recovered"), Some(key));
    let (maintenance, caller) = tokio::join!(resumed.recover_issue_roots(BOARD), retry);
    maintenance.unwrap();
    assert_eq!(caller.unwrap().id, id);
    assert_eq!(resumed.thread_state(BOARD, &root).await.unwrap().messages.len(), 1);
}

#[tokio::test]
async fn abandoned_issue_reservation_is_cancelled_after_deadline() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let caller = author();
    store
        .mutate_board(BOARD, &caller, BoardAction::Create { name: "Issues".into() })
        .await
        .unwrap();
    let err = admission::TEST_STOP_AFTER_ROOT
        .scope((), store.create_issue(BOARD, &caller, new_issue("abandoned"), None))
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "stopped after root reservation");
    let book = store.issue_book(BOARD).await.unwrap();
    assert!(book.issues.is_empty());
    let attempt = &book.root_attempts.values().next().unwrap().attempt;
    let resumed = Store::open(server.jetstream().await).await.unwrap();
    let (left, right) = tokio::join!(
        resumed.recover_issue_root_at(BOARD, attempt, attempt.deadline_ms),
        resumed.recover_issue_root_at(BOARD, attempt, attempt.deadline_ms)
    );
    left.unwrap();
    right.unwrap();
    assert_eq!(
        resumed.issue_book(BOARD).await.unwrap().root_attempts[&attempt.attempt_id]
            .phase
            .as_known(),
        Some(admission::Phase::Finished)
    );
    let replacement = admission::TEST_ROOT
        .scope(
            attempt.root.clone(),
            resumed.create_issue(BOARD, &caller, new_issue("replacement"), None),
        )
        .await
        .unwrap();
    assert_eq!(replacement.thread_id, attempt.root);
    assert_eq!(
        resumed.thread_state(BOARD, &attempt.root).await.unwrap().messages.len(),
        1
    );
}

fn create(board: board_domain::board::Board, caller: &Caller, title: &str) -> Mutation {
    Mutation {
        root_attempt: None,
        validated_canonical: None,
        request: Request::Create(new_issue(title)),
        caller: caller.clone(),
        board,
        create_id: new_issue_id(),
        now: 1,
        receipt: None,
    }
}

#[tokio::test]
async fn concurrent_first_writes_on_an_empty_ledger_admit_exactly_one() {
    let server = Server::start().await;
    let store = std::sync::Arc::new(Store::open(server.jetstream().await).await.unwrap());
    let caller = author();
    store
        .mutate_board(BOARD, &caller, BoardAction::Create { name: "Issues".into() })
        .await
        .unwrap();
    let (_, at) = store.issue_book_at(BOARD).await.unwrap();
    assert_eq!(at, 0, "a new board has an empty issue ledger");

    let board = store.board_state(BOARD).await.unwrap();
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let writers = ["left", "right"].map(|title| {
        let (store, barrier, caller) = (store.clone(), barrier.clone(), caller.clone());
        let command = create(board.clone(), &caller, title);
        tokio::spawn(async move {
            barrier.wait().await;
            store.commit_at(BOARD, &command, &caller.actor(), at).await.unwrap()
        })
    });
    let mut committed = 0;
    for writer in writers {
        committed += usize::from(writer.await.unwrap());
    }
    assert_eq!(committed, 1, "exactly one write gathered from the empty ledger appends");
    let (book, at) = store.issue_book_at(BOARD).await.unwrap();
    assert_eq!(book.issues.len(), 1, "the losing write appended nothing");

    let stale = create(store.board_state(BOARD).await.unwrap(), &caller, "stale");
    assert!(
        !store.commit_at(BOARD, &stale, &caller.actor(), 0).await.unwrap(),
        "a write gathered from an empty ledger conflicts once the ledger has events"
    );
    let regathered = create(store.board_state(BOARD).await.unwrap(), &caller, "regathered");
    assert!(
        store.commit_at(BOARD, &regathered, &caller.actor(), at).await.unwrap(),
        "the loser commits once it gathers again"
    );
}
