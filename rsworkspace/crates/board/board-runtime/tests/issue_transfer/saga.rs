use super::*;
use async_nats::jetstream::{
    self,
    stream::{Config, DiscardPolicy, Stream},
};
use board_domain::issue_book::{TransferId, TransferIdentity};
use board_runtime::issues::transfers::IssueLocation;
use buffa::Message;
use futures_util::StreamExt;
use trogonai_board_issues_proto::v1::IssueTransferRejected;

const C: &str = "brd_01jd0000000000000000000062";

async fn capacity_limited_stream(js: &jetstream::Context) -> Result<Stream> {
    Ok(js
        .create_stream(Config {
            name: "BOARD_EVENTS".into(),
            subjects: vec!["trogonai.board.v1.events.>".into()],
            allow_atomic_publish: true,
            max_messages_per_subject: 1000,
            discard: DiscardPolicy::New,
            discard_new_per_subject: true,
            ..Default::default()
        })
        .await?)
}

async fn limit_issue_appends(js: &jetstream::Context, stream: &Stream, board: &str, remaining: i64) -> Result<Config> {
    let ledger = format!("trogonai.board.v1.events.{board}.issue.issues");
    let (_, count) = stream.info_with_subjects(ledger).await?.next().await.unwrap()?;
    let original = stream.get_info().await?.config;
    let mut limited = original.clone();
    limited.max_messages_per_subject = i64::try_from(count)? + remaining;
    let mut subjects = stream.info_with_subjects(">").await?;
    while let Some(entry) = subjects.next().await {
        let (subject, stored) = entry?;
        anyhow::ensure!(
            i64::try_from(stored)? <= limited.max_messages_per_subject,
            "issue write limit {} would trim {stored} existing events on {subject}",
            limited.max_messages_per_subject
        );
    }
    js.update_stream(limited).await?;
    Ok(original)
}

async fn event_types(stream: &Stream, subject: &str) -> Result<Vec<String>> {
    let mut types = Vec::new();
    let mut next = 1;
    loop {
        let message = match stream.get_first_raw_message_by_subject(subject, next).await {
            Ok(message) => message,
            Err(error) if error.kind() == jetstream::stream::RawMessageErrorKind::NoMessageFound => return Ok(types),
            Err(error) => return Err(error.into()),
        };
        types.push(
            message
                .headers
                .get("Trogon-Event-Type")
                .map_or_else(String::new, |kind| kind.as_str().to_owned()),
        );
        next = message.sequence + 1;
    }
}

#[tokio::test]
async fn destination_owns_edits_and_history_after_source_stops() -> Result<()> {
    let source_server = common::Server::start_dedicated().await;
    let target_server = common::Server::start().await;
    let target_js = target_server.jetstream().await;
    let source = Store::open(source_server.jetstream().await)
        .await?
        .with_board_routes([(B.to_owned(), target_js.clone())])?;
    let who = owner();
    let callers = Credentials(who.clone(), None);
    for board in [A, B] {
        source
            .for_board(board)
            .await?
            .mutate_board(board, &who, BoardAction::Create { name: board.to_owned() })
            .await?;
    }
    let issue = source.create_issue(A, &who, data("Original"), None).await?;
    reply(&source, &who, A, &issue.thread_id, TRANSFER_COMMENT, "Before handoff").await?;
    source
        .mutate_issue_artifact(
            A,
            &who,
            &issue.id,
            ArtifactRequest::Create(NewArtifact {
                name: "Plan".into(),
                kind: ArtifactKind::Plan,
                body: "Original plan".into(),
            }),
            None,
        )
        .await?;

    let receipt = source
        .transfer_issue(A, &callers, &issue.id, B, Some(issue.revision), "move")
        .await?;
    assert_eq!(
        source
            .transfer_issue(A, &callers, &issue.id, B, Some(issue.revision), "move")
            .await?,
        receipt
    );
    assert!(
        source
            .update_issue(
                A,
                &who,
                &issue.id,
                None,
                vec![board_domain::issue::IssueChange::Title("Stale".into())],
                None
            )
            .await
            .is_err()
    );
    let source_address = source_server.address();
    drop(source);
    drop(source_server);
    assert!(!common::accepts_connections(&source_address).await);

    let destination = Store::open(target_js).await?;
    let updated = destination
        .update_issue(
            B,
            &who,
            &issue.id,
            Some(receipt.revision),
            vec![board_domain::issue::IssueChange::Title("Owned by destination".into())],
            None,
        )
        .await?;
    assert_eq!(updated.revision, receipt.revision + 1);
    assert_eq!(updated.data.title, "Owned by destination");
    assert_eq!(
        destination
            .read_thread(B, &who, &issue.thread_id)
            .await?
            .message(TRANSFER_COMMENT)
            .unwrap()
            .content
            .as_option()
            .unwrap()
            .markdown,
        "Before handoff"
    );
    assert_eq!(
        destination
            .get_issue_artifact(B, &who, &issue.id, 1)
            .await?
            .content
            .body,
        "Original plan"
    );
    let feed = Feed::new(&destination)
        .read_scoped(
            B,
            &who.access,
            FeedPage {
                after: None,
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
    assert!(
        feed.iter()
            .any(|item| matches!(&item.event, FeedPayload::Issue { kind, .. } if kind == "issue.created")),
        "destination feed is missing the original issue creation"
    );
    let deleted = Box::pin(destination.delete_issue(B, &who, &issue.id, updated.revision)).await?;
    assert_eq!(deleted.revision, updated.revision + 1);
    assert!(destination.read_thread(B, &who, &issue.thread_id).await.is_err());
    assert!(destination.get_issue_artifact(B, &who, &issue.id, 1).await.is_err());
    Ok(())
}

#[tokio::test]
async fn independent_destination_records_one_decision_per_attempt() -> Result<()> {
    let source_server = common::Server::start().await;
    let destination_server = common::Server::start().await;
    let source_js = source_server.jetstream().await;
    let destination_js = destination_server.jetstream().await;
    let destination = Store::open(destination_js.clone()).await?;
    let connect_source = async || {
        Store::open(source_js.clone())
            .await?
            .with_board_routes([(B.to_owned(), destination_js.clone())])
    };
    let first = connect_source().await?;
    let other = connect_source().await?;
    let who = owner();
    let callers = Credentials(who.clone(), None);
    first
        .mutate_board(A, &who, BoardAction::Create { name: A.into() })
        .await?;
    destination
        .mutate_board(B, &who, BoardAction::Create { name: B.into() })
        .await?;
    let native = destination.create_issue(B, &who, data("Existing"), None).await?;
    let collision = first.create_issue(A, &who, data("Collision"), None).await?;
    reply(
        &destination,
        &who,
        B,
        &native.thread_id,
        TRANSFER_COMMENT,
        "Destination",
    )
    .await?;
    reply(&first, &who, A, &collision.thread_id, TRANSFER_COMMENT, "Source").await?;
    for sender in [&first, &other] {
        let error = sender
            .transfer_issue(A, &callers, &collision.id, B, Some(1), "collides")
            .await
            .unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<TransferError>(),
                Some(TransferError::MessageConflict)
            ),
            "{error:#}"
        );
    }
    let edited = first
        .update_issue(
            A,
            &who,
            &collision.id,
            Some(1),
            vec![board_domain::issue::IssueChange::Title("Still mine".into())],
            None,
        )
        .await?;
    assert_eq!(edited.revision, 2);

    let one = first.create_issue(A, &who, data("One"), None).await?;
    let two = first.create_issue(A, &who, data("Two"), None).await?;
    let (accepted, duplicate, parallel) = tokio::join!(
        first.transfer_issue(A, &callers, &one.id, B, Some(1), "same"),
        other.transfer_issue(A, &callers, &one.id, B, Some(1), "same"),
        other.transfer_issue(A, &callers, &two.id, B, Some(1), "another"),
    );
    let accepted = accepted?;
    assert_eq!(accepted, duplicate?);
    let mut numbers = [accepted.destination.number, parallel?.destination.number];
    numbers.sort();
    assert_eq!(numbers, [2, 3]);
    assert_eq!(destination.list_issues(B, &who).await?.len(), 3);
    assert_eq!(first.list_issues(A, &who).await?, vec![edited]);
    Ok(())
}

#[tokio::test]
async fn accepted_transfer_recovers_after_source_completion_cannot_commit() -> Result<()> {
    let source_server = common::Server::start_restartable().await;
    let target_server = common::Server::start_restartable().await;
    let source_js = source_server.jetstream().await;
    let target_js = target_server.jetstream().await;
    let stream = capacity_limited_stream(&source_js).await?;
    let source = Store::open(source_js.clone())
        .await?
        .with_board_routes([(B.to_owned(), target_js.clone())])?;
    let target = Store::open(target_js).await?;
    let who = owner();
    let callers = Credentials(who.clone(), None);
    Box::pin(source.mutate_board(A, &who, BoardAction::Create { name: A.into() })).await?;
    Box::pin(target.mutate_board(B, &who, BoardAction::Create { name: B.into() })).await?;
    for title in ["First", "Second", "Third", "Fourth"] {
        Box::pin(source.create_issue(A, &who, data(title), None)).await?;
    }
    let issue = Box::pin(source.create_issue(A, &who, data("Handoff"), None)).await?;
    // Allow the source lock to commit and fail the subsequent completion append.
    let original_config = limit_issue_appends(&source_js, &stream, A, 1).await?;
    assert!(
        source
            .transfer_issue(A, &callers, &issue.id, B, Some(1), "recover")
            .await
            .is_err()
    );
    let accepted = target.get_issue(B, &who, &issue.id).await?;
    assert_eq!(accepted.number, 1);
    let edited = target
        .update_issue(
            B,
            &who,
            &issue.id,
            Some(accepted.revision),
            vec![board_domain::issue::IssueChange::Title("Already accepted".into())],
            None,
        )
        .await?;

    source_js.update_stream(original_config).await?;
    drop(source);
    drop(target);
    let source_server = source_server.restart().await;
    let target_server = target_server.restart().await;
    let target_js = target_server.jetstream().await;
    let source = Store::open(source_server.jetstream().await)
        .await?
        .with_board_routes([(B.to_owned(), target_js.clone())])?;
    assert!(
        source
            .update_issue(
                A,
                &who,
                &issue.id,
                None,
                vec![board_domain::issue::IssueChange::Title("Stale source".into())],
                None
            )
            .await
            .is_err()
    );
    Box::pin(source.reconcile_issue_transfers()).await?;
    assert!(!source.list_issues(A, &who).await?.iter().any(|i| i.id == issue.id));
    let receipt = source
        .transfer_issue(A, &callers, &issue.id, B, Some(1), "recover")
        .await?;
    assert_eq!(receipt.revision, accepted.revision);
    let target = Store::open(target_js).await?;
    assert_eq!(target.get_issue(B, &who, &issue.id).await?.revision, edited.revision);
    assert_eq!(
        Box::pin(target.create_issue(B, &who, data("Next"), None)).await?.number,
        2
    );
    Ok(())
}

#[tokio::test]
async fn unavailable_destination_decision_leaves_source_fenced_across_restart() -> Result<()> {
    let source_server = common::Server::start_restartable().await;
    let target_server = common::Server::start_restartable().await;
    let source_js = source_server.jetstream().await;
    let target_js = target_server.jetstream().await;
    let stream = capacity_limited_stream(&target_js).await?;
    let source = Store::open(source_js)
        .await?
        .with_board_routes([(B.to_owned(), target_js.clone())])?;
    let who = owner();
    let callers = Credentials(who.clone(), None);
    source
        .mutate_board(A, &who, BoardAction::Create { name: A.into() })
        .await?;
    let target = source.for_board(B).await?;
    target
        .mutate_board(B, &who, BoardAction::Create { name: B.into() })
        .await?;
    for title in ["First", "Second", "Third", "Fourth"] {
        target.create_issue(B, &who, data(title), None).await?;
    }
    let original_config = limit_issue_appends(&target_js, &stream, B, 0).await?;

    let issue = source.create_issue(A, &who, data("Pending"), None).await?;
    assert!(
        source
            .transfer_issue(A, &callers, &issue.id, B, Some(1), "retry")
            .await
            .is_err()
    );
    drop(source);
    let source_server = source_server.restart().await;
    let source = Store::open(source_server.jetstream().await)
        .await?
        .with_board_routes([(B.to_owned(), target_js.clone())])?;
    assert!(
        source
            .update_issue(
                A,
                &who,
                &issue.id,
                Some(1),
                vec![board_domain::issue::IssueChange::Title("Wrong writer".into())],
                None
            )
            .await
            .is_err()
    );
    assert!(source.for_board(B).await?.get_issue(B, &who, &issue.id).await.is_err());

    target_js.update_stream(original_config).await?;
    let receipt = source
        .transfer_issue(A, &callers, &issue.id, B, Some(1), "retry")
        .await?;
    assert_eq!(receipt.destination.number, 5);
    assert_eq!(
        source
            .for_board(B)
            .await?
            .get_issue(B, &who, &issue.id)
            .await?
            .data
            .title,
        "Pending"
    );
    Ok(())
}

#[tokio::test]
async fn cross_source_key_collision_keeps_winner_and_unlocks_loser() -> Result<()> {
    let source_a_server = common::Server::start_restartable().await;
    let source_c_server = common::Server::start_restartable().await;
    let destination_server = common::Server::start_restartable().await;
    let collision = Box::pin(reject_competing_transfer(
        &source_a_server,
        &source_c_server,
        &destination_server,
    ))
    .await?;
    let source_a_server = source_a_server.restart().await;
    let source_c_server = source_c_server.restart().await;
    let destination_server = destination_server.restart().await;
    Box::pin(verify_collision_recovery(
        &source_a_server,
        &source_c_server,
        &destination_server,
        collision,
    ))
    .await
}

struct InterruptedCollision {
    loser: board_domain::issue::Issue,
    loser_transfer_id: TransferId,
    rejection_sequence: u64,
    receipt: TransferReceipt,
}

async fn reject_competing_transfer(
    source_a_server: &common::Server,
    source_c_server: &common::Server,
    destination_server: &common::Server,
) -> Result<InterruptedCollision> {
    let source_c_js = source_c_server.jetstream().await;
    let source_c_stream = capacity_limited_stream(&source_c_js).await?;
    let destination_js = destination_server.jetstream().await;
    let stream = capacity_limited_stream(&destination_js).await?;
    let destination = Store::open(destination_js.clone()).await?;
    let source_a = Store::open(source_a_server.jetstream().await)
        .await?
        .with_board_routes([(B.to_owned(), destination_js.clone())])?;
    let source_c = Store::open(source_c_js.clone())
        .await?
        .with_board_routes([(B.to_owned(), destination_js.clone())])?;
    let who = owner();
    let callers = Credentials(who.clone(), None);
    source_a
        .mutate_board(A, &who, BoardAction::Create { name: A.into() })
        .await?;
    source_c
        .mutate_board(C, &who, BoardAction::Create { name: C.into() })
        .await?;
    destination
        .mutate_board(B, &who, BoardAction::Create { name: B.into() })
        .await?;
    let anchors = ["First", "Second", "Third", "Fourth"];
    for (store, board) in [(&destination, B), (&source_c, C)] {
        for title in anchors {
            Box::pin(store.create_issue(board, &who, data(title), None)).await?;
        }
    }
    let winner = Box::pin(source_a.create_issue(A, &who, data("Winner"), None)).await?;
    let loser = Box::pin(source_c.create_issue(C, &who, data("Loser"), None)).await?;
    let loser_transfer_id = TransferIdentity::new(
        IssueLocation {
            board: C.into(),
            id: loser.id.clone(),
            number: loser.number,
        },
        B,
        who.actor(),
        "shared",
        None,
    )
    .unwrap()
    .id();

    let original_config = limit_issue_appends(&destination_js, &stream, B, 0).await?;
    let source_c_config = limit_issue_appends(&source_c_js, &source_c_stream, C, 1).await?;
    assert!(
        source_a
            .transfer_issue(A, &callers, &winner.id, B, None, "shared")
            .await
            .is_err()
    );
    assert!(
        source_c
            .transfer_issue(C, &callers, &loser.id, B, None, "shared")
            .await
            .is_err()
    );
    assert_transfer_locked(&source_a, A, &who, &winner).await?;
    assert_transfer_locked(&source_c, C, &who, &loser).await?;

    destination_js.update_stream(original_config).await?;
    let receipt = source_a
        .transfer_issue(A, &callers, &winner.id, B, None, "shared")
        .await?;
    assert!(
        source_c
            .transfer_issue(C, &callers, &loser.id, B, None, "shared")
            .await
            .is_err()
    );
    let rejection_sequence = assert_destination_rejection(&destination_js, &loser_transfer_id).await?;
    assert_transfer_locked(&source_c, C, &who, &loser).await?;
    source_c_js.update_stream(source_c_config).await?;
    assert_transfer_locked(&source_c, C, &who, &loser).await?;
    let issues = destination.list_issues(B, &who).await?;
    assert_eq!(issues.len(), anchors.len() + 1);
    assert!(issues.iter().any(|issue| issue.id == winner.id));
    assert!(!issues.iter().any(|issue| issue.id == loser.id));

    assert_eq!(
        source_a
            .transfer_issue(A, &callers, &winner.id, B, None, "shared")
            .await?,
        receipt
    );

    Ok(InterruptedCollision {
        loser,
        loser_transfer_id,
        rejection_sequence,
        receipt,
    })
}

async fn verify_collision_recovery(
    source_a_server: &common::Server,
    source_c_server: &common::Server,
    destination_server: &common::Server,
    collision: InterruptedCollision,
) -> Result<()> {
    let InterruptedCollision {
        loser,
        loser_transfer_id,
        rejection_sequence,
        receipt,
    } = collision;
    let who = owner();
    let callers = Credentials(who.clone(), None);
    let destination_js = destination_server.jetstream().await;
    let destination = Store::open(destination_js.clone()).await?;
    let source_a = Store::open(source_a_server.jetstream().await)
        .await?
        .with_board_routes([(B.to_owned(), destination_js.clone())])?;
    let source_c = Store::open(source_c_server.jetstream().await)
        .await?
        .with_board_routes([(B.to_owned(), destination_js.clone())])?;
    assert_transfer_locked(&source_c, C, &who, &loser).await?;
    source_a.reconcile_issue_transfers().await?;
    source_c.reconcile_issue_transfers().await?;
    let edited = source_c
        .update_issue(
            C,
            &who,
            &loser.id,
            Some(loser.revision),
            vec![board_domain::issue::IssueChange::Title("Still source".into())],
            None,
        )
        .await?;
    assert_eq!(edited.data.title, "Still source");
    assert_eq!(
        source_a
            .transfer_issue(A, &callers, &receipt.source.id, B, None, "shared")
            .await?,
        receipt
    );
    let error = source_c
        .transfer_issue(C, &callers, &loser.id, B, None, "shared")
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<board_domain::issue::IssueError>(),
            Some(board_domain::issue::IssueError::KeyConflict)
        ),
        "{error:#}"
    );
    assert_eq!(
        assert_destination_rejection(&destination_js, &loser_transfer_id).await?,
        rejection_sequence
    );
    assert!(destination.get_issue(B, &who, &loser.id).await.is_err());
    let source_only = Credentials(who.clone(), Some(C));
    assert_eq!(
        source_c.resolve_issue_location(C, &source_only, &loser.id).await?,
        IssueLocation {
            board: C.into(),
            id: loser.id.clone(),
            number: loser.number,
        }
    );
    let destination_only = Credentials(who.clone(), Some(B));
    assert!(
        destination
            .resolve_issue_location(B, &destination_only, &loser.id)
            .await
            .is_err()
    );
    Ok(())
}

async fn assert_destination_rejection(destination: &jetstream::Context, id: &TransferId) -> Result<u64> {
    let stream = destination.get_stream("BOARD_EVENTS").await?;
    let record = stream
        .get_last_raw_message_by_subject(&format!("trogonai.board.v1.events.{B}.issue.issues"))
        .await?;
    let kind = record
        .headers
        .get(trogon_decider_nats::TROGON_EVENT_TYPE)
        .map(|value| value.as_str());
    assert_eq!(kind, Some("issue.transfer_rejected"));
    let event = IssueTransferRejected::decode_from_slice(&record.payload)?;
    let rejection = event.rejection.as_option().expect("persisted transfer rejection");
    assert_eq!(rejection.transfer_id, id.as_str());
    assert_eq!(rejection.reason, "key_conflict");
    Ok(record.sequence)
}

async fn assert_transfer_locked(
    store: &Store,
    board: &str,
    who: &Caller,
    issue: &board_domain::issue::Issue,
) -> Result<()> {
    let error = store
        .update_issue(
            board,
            who,
            &issue.id,
            Some(issue.revision),
            vec![board_domain::issue::IssueChange::Title("Locked".into())],
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<board_domain::issue::IssueError>(),
            Some(board_domain::issue::IssueError::TransferLocked { .. })
        ),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn interrupted_deletion_recovers_each_fence_before_content_is_available() -> Result<()> {
    let broker = common::Server::start_restartable().await;
    let js = broker.jetstream().await;
    let stream = capacity_limited_stream(&js).await?;
    let store = Store::open(js.clone()).await?;
    let who = owner();
    boards(&store, &who).await?;
    let other = store.create_issue(A, &who, data("Unrelated issue"), None).await?;
    let issue = store.create_issue(A, &who, data("Deletion recovery"), None).await?;
    let artifact = |index| {
        ArtifactRequest::Create(NewArtifact {
            name: format!("Plan {index}"),
            kind: ArtifactKind::Plan,
            body: format!("Version {index}"),
        })
    };
    // Leave room for the deletion decision while filling the artifacts subject so its fence fails.
    let ledger = format!("trogonai.board.v1.events.{A}.issue.issues");
    let capacity = i64::try_from(event_types(&stream, &ledger).await?.len())? + 1;
    for index in 0..capacity {
        store
            .mutate_issue_artifact(A, &who, &issue.id, artifact(index), None)
            .await?;
    }
    let original = stream.get_info().await?.config;
    let mut limited = original.clone();
    limited.max_messages_per_subject = capacity;
    js.update_stream(limited).await?;
    assert!(store.delete_issue(A, &who, &issue.id, issue.revision).await.is_err());
    let decided = store.deleted_issue(A, &who, &issue.id).await?;
    assert!(store.read_thread(A, &who, &issue.thread_id).await.is_err());
    assert!(store.read_thread(A, &who, &other.thread_id).await?.root().is_some());
    let thread = format!("trogonai.board.v1.events.{A}.thread.{}", issue.thread_id);
    let artifacts = format!("trogonai.board.v1.events.{A}.artifacts.artifacts-{}", issue.id);
    let marker = format!("trogonai.board.v1.events.{A}.issue_deleted.{}", issue.id);
    let first_fence = stream.get_last_raw_message_by_subject(&thread).await?;
    assert_eq!(
        first_fence.headers.get("Trogon-Event-Type").unwrap().as_str(),
        "issue.deletion_fence"
    );
    assert_eq!(
        event_types(&stream, &marker).await?,
        ["issue.deletion_started", "issue.deletion_thread_fenced"]
    );
    let stale_artifacts = stream.get_last_raw_message_by_subject(&artifacts).await?.sequence;
    drop((store, stream, js));

    let broker = broker.restart().await;
    let js = broker.jetstream().await;
    js.update_stream(original).await?;
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let store = Store::open(js.clone()).await?;
    assert!(store.read_thread(A, &who, &issue.thread_id).await.is_err());
    assert!(
        store
            .write_message(A, &who, &issue.thread_id, None, ThreadAction::AttachTask)
            .await
            .is_err()
    );
    assert!(
        store
            .mutate_issue_artifact(A, &who, &issue.id, artifact(6), None)
            .await
            .is_err()
    );
    Box::pin(TaskQueue::open(&store).await?.tick(A)).await?;
    let marker_position = stream.get_last_raw_message_by_subject(&marker).await?.sequence;
    let recovered = store.delete_issue(A, &who, &issue.id, issue.revision).await?;
    assert_eq!(recovered.deleted_at_ms, decided.deleted_at_ms);
    assert_eq!(recovered.principal, decided.principal);
    assert_eq!(recovered.revision, issue.revision + 1);
    assert!(
        store
            .delete_issue(A, &who, &issue.id, recovered.revision)
            .await
            .is_err()
    );
    assert_eq!(
        stream.get_last_raw_message_by_subject(&marker).await?.sequence,
        marker_position
    );
    assert_eq!(
        stream.get_last_raw_message_by_subject(&thread).await?.sequence,
        first_fence.sequence
    );
    let fence = stream.get_last_raw_message_by_subject(&artifacts).await?;
    assert_eq!(
        fence.headers.get("Trogon-Event-Type").unwrap().as_str(),
        "issue.deletion_fence"
    );
    assert!(fence.sequence < marker_position);
    assert_eq!(
        event_types(&stream, &marker).await?,
        [
            "issue.deletion_started",
            "issue.deletion_thread_fenced",
            "issue.deletion_artifacts_fenced",
            "issue.deleted",
        ]
    );
    for subject in [&thread, &artifacts] {
        assert_eq!(
            event_types(&stream, subject)
                .await?
                .iter()
                .filter(|kind| *kind == "issue.deletion_fence")
                .count(),
            1
        );
    }
    let stale = js
        .send_publish(
            artifacts,
            jetstream::message::PublishMessage::build().expected_last_subject_sequence(stale_artifacts),
        )
        .await?
        .await;
    assert!(stale.is_err());
    Ok(())
}

#[tokio::test]
async fn poisoned_ledger_does_not_stop_transfer_discovery() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let who = owner();
    boards(&store, &who).await?;
    let ids = store.tenant_board_ids().await?;
    let poisoned = &ids[0];
    let healthy = &ids[1];
    store.create_issue(healthy, &who, data("healthy"), None).await?;
    let subject = format!("trogonai.board.v1.events.{poisoned}.issue.issues");
    let bad = js.publish(subject.clone(), vec![0xff].into()).await?.await?.sequence;
    let later = js.publish(subject, vec![0xfe].into()).await?.await?.sequence;
    let result = store.reconcile_issue_transfers().await;
    assert!(result.is_ok(), "one poisoned board stopped recovery: {result:?}");
    let snapshots = js.get_key_value("board-snapshots").await?;
    assert!(snapshots.get(format!("transfer_scanner.{healthy}")).await?.is_some());
    assert_eq!(
        snapshots.get(format!("transfer_scanner.{poisoned}")).await?.as_deref(),
        Some(later.to_be_bytes().as_slice())
    );
    let marker = format!("transfer_scanner_poison.{poisoned}.{bad}");
    let before = snapshots.entry(&marker).await?;
    assert!(before.is_some(), "poison record needs durable evidence");
    store.reconcile_issue_transfers().await?;
    assert_eq!(
        before.map(|e| e.revision),
        snapshots.entry(&marker).await?.map(|e| e.revision)
    );
    Ok(())
}
