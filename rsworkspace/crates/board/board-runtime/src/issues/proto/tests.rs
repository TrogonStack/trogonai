use super::*;
#[cfg(feature = "test-support")]
use crate::test_support::Server;
#[cfg(feature = "test-support")]
use board_domain::board::{AccessContext, BoardAction, Permission, Principal};
use board_domain::issue::{IssueStatus, NewIssue};
#[cfg(feature = "test-support")]
use board_domain::transfer_process::RecordTransferProgress;
#[cfg(feature = "test-support")]
use tokio::sync::Barrier;
use trogon_decider::{EventData, EventDecode, EventType};
#[cfg(feature = "test-support")]
use trogon_decider_runtime::{StreamPosition, snapshot::EncodedSnapshot};

fn issue(id: &str, number: u64, revision: u64) -> Issue {
    Issue {
        silent_mentions: Default::default(),
        attachments: Vec::new(),
        attachment_origin: None,
        id: id.to_owned(),
        number,
        revision,
        pinned: false,
        author: "owner".to_owned(),
        created_at_ms: 10,
        updated_at_ms: 20,
        reopened_at_ms: None,
        data: NewIssue {
            tenant: Default::default(),
            channel: "dev".parse().unwrap(),
            title: "Transfer me".to_owned(),
            body: String::new(),
            status: IssueStatus::Todo,
            assignees: Default::default(),
            labels: Default::default(),
            issue_type: None,
            milestone: None,
            fields: Default::default(),
        },
    }
}

fn lock() -> TransferLock {
    let identity = TransferIdentity::new(
        IssueLocation {
            board: "board-a".to_owned(),
            id: "issue-1".to_owned(),
            number: 7,
        },
        "board-b",
        "actor",
        "key",
        Some(3),
    )
    .unwrap();
    TransferLock::new(identity, issue("issue-1", 7, 3), "board-a", 7, 1_000).unwrap()
}

#[cfg(feature = "test-support")]
fn competing_lock() -> TransferLock {
    let identity = TransferIdentity::new(
        IssueLocation {
            board: "board-c".to_owned(),
            id: "issue-2".to_owned(),
            number: 8,
        },
        "board-b",
        "actor",
        "key",
        Some(3),
    )
    .unwrap();
    TransferLock::new(identity, issue("issue-2", 8, 3), "board-c", 8, 1_000).unwrap()
}

fn arrival(lock: &TransferLock) -> TransferArrival {
    let mut accepted = lock.issue.clone();
    accepted.number = 11;
    accepted.revision = 4;
    let receipt = TransferReceipt {
        transfer_id: lock.id.clone(),
        source: lock.identity.source.clone(),
        destination: IssueLocation {
            board: "board-b".to_owned(),
            id: accepted.id.clone(),
            number: accepted.number,
        },
        revision: accepted.revision,
    };
    TransferArrival::new(Transfer::from_lock(lock, receipt).unwrap(), accepted).unwrap()
}

fn catalog_entry(name: &str, revision: u64) -> CatalogEntry {
    CatalogEntry {
        id: "severity".to_owned(),
        name: name.to_owned(),
        description: String::new(),
        definition: Definition::Label {
            color: "123456".to_owned(),
        },
        revision,
    }
}

fn round_trip(event: TransferEvent) -> TransferEvent {
    let ledger = event.ledger_event();
    let encoded = EventEncode::encode(&ledger).unwrap();
    let decoded = <LedgerEvent as EventDecode>::decode(EventData::new(ledger.event_type().unwrap(), &encoded))
        .unwrap()
        .into_decoded()
        .unwrap();
    decode_transfer(&decoded).unwrap().unwrap()
}

#[test]
fn saga_events_round_trip_through_the_issue_book_protobuf_codec() {
    let lock_value = lock();
    let arrival = arrival(&lock_value);
    let rejection = TransferRejection::new(lock_value.identity.clone(), "rejected").unwrap();

    assert_eq!(
        round_trip(TransferEvent::Locked(lock_value)),
        TransferEvent::Locked(lock())
    );
    assert_eq!(
        round_trip(TransferEvent::Arrived {
            transfer: arrival.transfer.clone(),
            issue: arrival.issue.clone(),
        }),
        TransferEvent::Arrived {
            transfer: arrival.transfer,
            issue: arrival.issue,
        }
    );
    assert_eq!(
        round_trip(TransferEvent::Rejected(rejection.clone())),
        TransferEvent::Rejected(rejection.clone())
    );
    assert_eq!(
        round_trip(TransferEvent::Unlocked(rejection.clone())),
        TransferEvent::Unlocked(rejection)
    );
}

#[test]
fn saga_snapshots_restore_the_fencing_and_decision_indexes() {
    let lock = lock();
    let mut book = Book::default();
    book.issues.insert(lock.issue.id.clone(), lock.issue.clone());
    book.numbers.insert(lock.issue.number, lock.issue.id.clone());
    let book = book
        .evolve(&TransferEvent::Locked(lock.clone()).ledger_event())
        .unwrap();
    assert!(matches!(book.get("issue-1"), Err(IssueError::TransferLocked { .. })));
    assert!(matches!(book.get("#7"), Err(IssueError::TransferLocked { .. })));

    let restored = Book::from_state(book.to_state()).unwrap();
    assert_eq!(restored.transfers.saga.lock(&lock.id), Some(&lock));
    assert!(matches!(
        restored.get("issue-1"),
        Err(IssueError::TransferLocked { .. })
    ));

    let rejection = TransferRejection::new(lock.identity, "rejected").unwrap();
    let book = restored
        .evolve(&TransferEvent::Rejected(rejection.clone()).ledger_event())
        .unwrap()
        .evolve(&TransferEvent::Unlocked(rejection.clone()).ledger_event())
        .unwrap();
    let restored = Book::from_state(book.to_state()).unwrap();
    assert_eq!(
        restored.transfers.saga.retry("actor", "key"),
        Some(TransferRetry::Unlocked(rejection))
    );
    assert!(restored.get("issue-1").is_ok());
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn an_ambiguous_snapshot_is_rejected_and_replayed_from_the_stream() -> Result<()> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let board = "brd-01jd0000000000000000000063";
    let who = Caller {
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
    };
    store
        .mutate_board(board, &who, BoardAction::Create { name: board.into() })
        .await?;
    let created = store
        .create_issue(board, &who, issue("issue-1", 1, 1).data, None)
        .await?;

    let winner_lock = lock();
    let loser_lock = competing_lock();
    let winner = arrival(&winner_lock);
    let rejection = TransferRejection::new(loser_lock.identity, "key_conflict").unwrap();
    let book = Book::default()
        .evolve(
            &TransferEvent::Arrived {
                transfer: winner.transfer,
                issue: winner.issue,
            }
            .ledger_event(),
        )
        .unwrap()
        .evolve(&TransferEvent::Rejected(rejection).ledger_event())
        .unwrap();
    let mut ambiguous = book.to_state();
    ambiguous.transfers.as_option_mut().unwrap().requests.clear();
    let payload = ambiguous.encode_to_vec();
    assert!(<Book as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&payload)).is_err());

    let ledger = format!("trogonai.board.v1.events.{board}.issue.{STREAM}");
    let head = store.stream().get_last_raw_message_by_subject(&ledger).await?.sequence;
    let snapshot_type = <Book as SnapshotType>::snapshot_type()?;
    let snapshot =
        EncodedSnapshot::new(snapshot_type.as_str(), StreamPosition::try_new(head)?, payload).into_bytes()?;
    store
        .snapshots
        .put(format!("read.v1.{board}.{STREAM}"), snapshot.into())
        .await?;

    let replayed = store.get_issue(board, &who, &created.id).await?;
    assert_eq!(replayed.id, created.id);
    assert_eq!(replayed.revision, created.revision);
    Ok(())
}

#[test]
fn a_duplicate_arrival_does_not_overwrite_newer_issue_state() {
    let lock = lock();
    let arrival = arrival(&lock);
    let event = TransferEvent::Arrived {
        transfer: arrival.transfer.clone(),
        issue: arrival.issue.clone(),
    };
    let mut book = Book::default().evolve(&event.ledger_event()).unwrap();
    book.issues.get_mut("issue-1").unwrap().data.title = "Newer title".to_owned();

    let book = book.evolve(&event.ledger_event()).unwrap();
    assert_eq!(book.issues.get("issue-1").unwrap().data.title, "Newer title");

    let mut conflicting = arrival;
    conflicting.issue.data.title = "Conflicting".to_owned();
    let conflict = TransferEvent::Arrived {
        transfer: conflicting.transfer,
        issue: conflicting.issue,
    };
    assert!(book.evolve(&conflict.ledger_event()).is_err());
}

#[test]
fn catalog_changes_that_would_migrate_a_locked_issue_are_fenced() {
    let lock = lock();
    let mut book = Book::default();
    let mut issue = lock.issue.clone();
    issue.data.labels.insert("old".to_owned());
    book.catalog
        .entries
        .insert("severity".to_owned(), catalog_entry("old", 1));
    book.issues.insert(issue.id.clone(), issue);
    let book = book.evolve(&TransferEvent::Locked(lock).ledger_event()).unwrap();
    let event = CatalogEvent {
        actor: Some("actor".to_owned()),
        id: "severity".to_owned(),
        entry: Some(catalog_entry("new", 2)),
        revision: 2,
        at_ms: 30,
    };

    assert!(matches!(
        book.evolve(&event.ledger_event()),
        Err(IssueError::TransferLocked { .. })
    ));
}

#[test]
fn catalog_changes_that_would_invalidate_a_locked_suggestion_are_fenced() {
    let lock = lock();
    let mut book = Book::default();
    book.catalog.managed.insert(CatalogKind::Label);
    book.catalog
        .entries
        .insert("severity".to_owned(), catalog_entry("old", 1));
    book.issues.insert(lock.issue.id.clone(), lock.issue.clone());
    book.suggestions
        .by_issue
        .entry(lock.issue.id.clone())
        .or_default()
        .insert(
            "suggestion-1".to_owned(),
            Suggestion {
                id: "suggestion-1".to_owned(),
                issue_id: lock.issue.id.clone(),
                actor_id: "actor".to_owned(),
                proposal: Proposal {
                    action: Action::AddLabel("old".to_owned()),
                    confidence: None,
                    rationale: None,
                },
                created_at_ms: 10,
                state: State::Pending,
                resolved_by: None,
                resolved_at_ms: None,
                issue_event_revision: None,
            },
        );
    let book = book.evolve(&TransferEvent::Locked(lock).ledger_event()).unwrap();
    let event = CatalogEvent {
        actor: Some("actor".to_owned()),
        id: "severity".to_owned(),
        entry: Some(catalog_entry("new", 2)),
        revision: 2,
        at_ms: 30,
    };

    assert!(matches!(
        book.evolve(&event.ledger_event()),
        Err(IssueError::TransferLocked { .. })
    ));
}

#[test]
fn deployed_ledger_events_decode_to_the_complete_domain_record() {
    let expected_issue = issue("issue-1", 1, 2);
    let source = IssueLocation {
        board: "source".into(),
        id: "issue-1".into(),
        number: 1,
    };
    let identity = TransferIdentity::new(source.clone(), "dest", "owner", "request-1", Some(1)).unwrap();
    let transfer = Transfer {
        receipt: TransferReceipt {
            transfer_id: identity.id(),
            source,
            destination: IssueLocation {
                board: "dest".into(),
                id: "issue-1".into(),
                number: 1,
            },
            revision: 2,
        },
        home: "source".into(),
        home_number: 1,
        channel: "dev".parse().unwrap(),
        actor: "owner".into(),
        key: "request-1".into(),
        expected: Some(1),
    };
    let suggestion = Suggestion {
        id: "suggestion-1".into(),
        issue_id: "issue-1".into(),
        actor_id: "owner".into(),
        proposal: Proposal {
            action: Action::AddLabel("urgent".into()),
            confidence: Some(Confidence::High),
            rationale: Some("triage".into()),
        },
        created_at_ms: 10,
        state: State::Pending,
        resolved_by: None,
        resolved_at_ms: None,
        issue_event_revision: None,
    };
    let tombstone = DeletedIssue {
        id: "issue-1".into(),
        number: 1,
        revision: 3,
        channel: "dev".parse().unwrap(),
        actor: "owner".into(),
        principal: board_domain::board::Principal::Person("owner".to_owned().try_into().unwrap()),
        deleted_at_ms: 30,
    };
    let mut expected = vec![
        tombstone.ledger_event(),
        TransferEvent::Arrived {
            transfer: transfer.clone(),
            issue: Box::new(expected_issue.clone()),
        }
        .ledger_event(),
        TransferEvent::Departed(transfer).ledger_event(),
        TransferEvent::Suggestion(Box::new(TransferredSuggestion {
            item: suggestion.clone(),
            retry: None,
        }))
        .ledger_event(),
        SuggestionEvent {
            suggestion,
            receipt: None,
        }
        .ledger_event(),
        CatalogEvent {
            actor: Some("owner".into()),
            id: "priority".into(),
            revision: 2,
            entry: None,
            at_ms: 20,
        }
        .ledger_event(),
    ];
    for kind in [
        Kind::Created,
        Kind::Updated,
        Kind::Closed,
        Kind::Reopened,
        Kind::StatusChanged,
    ] {
        expected.push(
            IssueEvent {
                issue: expected_issue.clone(),
                actor: "owner".into(),
                kind,
                receipt: Some(Receipt {
                    key: "request-1".into(),
                    fingerprint: std::array::from_fn(|index| index as u8),
                }),
                status_change: None,
                work: None,
                approval: None,
                duplicate_change: None,
                uploads: vec![],
            }
            .ledger_event()
            .unwrap(),
        );
    }
    for mut event in expected {
        if let Some(IssueBookEventCase::TransferredOut(value)) = &mut event.event {
            value.legacy_atomic = true;
        }
        if let Some(IssueBookEventCase::TransferredIn(value)) = &mut event.event {
            value.legacy_atomic = true;
        }
        let tag = event.kind();
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../platform/trogonai-proto/src/issues/codec/fixtures")
            .join(format!("{tag}.json"));
        let bytes = std::fs::read(file).unwrap();
        let decoded = <LedgerEvent as EventDecode>::decode(EventData::new(tag, &bytes))
            .unwrap()
            .into_decoded()
            .unwrap();
        assert_eq!(decoded, event, "{tag}");
    }
}

fn deployed_transfer_record(tag: &str) -> LedgerEvent {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/issues/proto/fixtures")
        .join(format!("{tag}.json"));
    let bytes = std::fs::read(path).unwrap();
    <LedgerEvent as EventDecode>::decode(EventData::new(tag, &bytes))
        .unwrap()
        .into_decoded()
        .unwrap()
}

#[test]
fn deployed_atomic_transfer_replays_source_destination_and_suggestions_without_a_lock() {
    let mut source = Book::default();
    for tag in ["issue.created", "issue.updated", "issue.suggestion_changed"] {
        source = source.evolve(&deployed_transfer_record(tag)).unwrap();
    }
    assert_eq!(source.get("issue-1").unwrap(), &issue("issue-1", 1, 2));
    let suggestion = source.suggestions.by_issue["issue-1"]["suggestion-1"].clone();
    let departure = deployed_transfer_record("issue.transferred_out");
    assert!(matches!(&departure.event, Some(IssueBookEventCase::TransferredOut(value)) if value.legacy_atomic));
    source = source.evolve(&departure).unwrap();
    assert!(source.issues.is_empty());
    assert!(source.numbers.is_empty());
    assert!(source.suggestions.by_issue.is_empty());
    assert_eq!(source.transfers.aliases[&1], "issue-1");
    let moved = &source.transfers.moved["issue-1"];
    assert_eq!(source.transfers.receipts["owner"]["request-1"], *moved);
    assert_eq!(source.transfers.saga.to_parts(), TransferSagaParts::default());
    assert_eq!(
        source.transfers.saga.decide(TransferCommand::Depart(moved.clone())),
        Err(TransferSagaError::MissingLock)
    );
    let arrival = deployed_transfer_record("issue.transferred_in");
    assert!(matches!(&arrival.event, Some(IssueBookEventCase::TransferredIn(value)) if value.legacy_atomic));
    let destination = Book::default()
        .evolve(&arrival)
        .unwrap()
        .evolve(&deployed_transfer_record("issue.suggestion_transferred"))
        .unwrap();
    assert_eq!(destination.get("issue-1").unwrap(), &issue("issue-1", 7, 3));
    assert_eq!(destination.numbers[&7], "issue-1");
    assert_eq!(destination.suggestions.by_issue["issue-1"]["suggestion-1"], suggestion);
    assert_eq!(destination.transfers.saga.to_parts(), TransferSagaParts::default());
}

#[test]
fn protobuf_transfer_records_cannot_claim_atomic_journal_provenance() {
    for tag in ["issue.transferred_out", "issue.transferred_in"] {
        let record = deployed_transfer_record(tag);
        let bytes = EventEncode::encode(&record).unwrap();
        assert!(<LedgerEvent as EventDecode>::decode(EventData::new(tag, &bytes)).is_err());
    }
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn concurrent_starts_append_one_lock_receipt() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let board = "brd-01jd0000000000000000000000";
    let lock = lock();
    let command = RecordTransferProgress {
        event: v1::TransferProcessEvent {
            event: Some(transfer_lock_to_proto(&lock).into()),
        },
        id: lock.id,
    };
    let barrier = Barrier::new(2);
    let run = || async {
        barrier.wait().await;
        store.record_transfer_progress(board, &command).await.unwrap()
    };
    let (first, second) = tokio::join!(run(), run());
    assert_ne!(first, second);
    let subject = format!("trogonai.board.v1.events.{board}.issue_transfer.{}", command.id);
    let first = store
        .stream()
        .get_first_raw_message_by_subject(&subject, 1)
        .await
        .unwrap();
    let last = store.stream().get_last_raw_message_by_subject(&subject).await.unwrap();
    assert_eq!(first.sequence, last.sequence);
}
