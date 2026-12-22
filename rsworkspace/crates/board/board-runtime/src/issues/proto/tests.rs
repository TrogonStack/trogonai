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

#[test]
fn stored_resource_ids_require_their_own_prefix() {
    let mut entry = v1::TriageEntry {
        id: "tre_01jd0000000000000000000001".into(),
        issue_id: "iss_01jd0000000000000000000001".into(),
        form_id: "form".into(),
        state: "pending".into(),
        ..Default::default()
    };
    assert!(triage::entry_from_proto(&entry).is_ok());
    entry.id = entry.issue_id.clone();
    assert!(triage::entry_from_proto(&entry).is_err());
    entry.id = "tre_01jd0000000000000000000001".into();
    entry.issue_id = "issue".into();
    assert!(triage::entry_from_proto(&entry).is_err());
}

#[test]
fn stored_resource_ids_reject_unprefixed_workflow_steps() {
    let change = |id: &str| v1::StatusChange {
        to: v1::StatusDescriptor::default().into(),
        to_step: v1::StatusStepDescriptor {
            id: id.into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    assert!(status_change_from_proto(&change("wfs_in-progress")).is_ok());
    assert!(status_change_from_proto(&change("in-progress")).is_err());
}

#[test]
fn stored_resource_ids_require_a_suggestion_and_its_issue() {
    let mut item = v1::Suggestion {
        id: "sug_01jd0000000000000000000001".into(),
        issue_id: "iss_01jd0000000000000000000001".into(),
        proposal: proposal_to_proto(&Proposal {
            action: Action::AddLabel("bug".into()),
            confidence: None,
            rationale: None,
        })
        .into(),
        state: suggestion_state_to_proto(State::Pending).into(),
        ..Default::default()
    };
    assert!(suggestion_from_proto(&item).is_ok());
    item.id = "01jd0000000000000000000001".into();
    assert!(suggestion_from_proto(&item).is_err());
    item.id = "sug_01jd0000000000000000000001".into();
    item.issue_id = item.id.clone();
    assert!(suggestion_from_proto(&item).is_err());
}

fn issue(id: &str, number: u64, revision: u64) -> Issue {
    Issue {
        silent_mentions: Default::default(),
        attachments: Vec::new(),
        attachment_origin: None,
        id: id.to_owned(),
        thread_id: board_domain::board::issue_thread_id(id).unwrap(),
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
        workflow_step_id: None,
        started_at_ms: None,
    }
}

fn lock() -> TransferLock {
    let identity = TransferIdentity::new(
        IssueLocation {
            board: "brd_01jd0000000000000000000001".to_owned(),
            id: "iss_01jd0000000000000000000001".to_owned(),
            number: 7,
        },
        "brd_01jd0000000000000000000002",
        "actor",
        "key",
        Some(3),
    )
    .unwrap();
    TransferLock::new(
        identity,
        issue("iss_01jd0000000000000000000001", 7, 3),
        "brd_01jd0000000000000000000001",
        7,
        1_000,
    )
    .unwrap()
}

#[cfg(feature = "test-support")]
fn competing_lock() -> TransferLock {
    let identity = TransferIdentity::new(
        IssueLocation {
            board: "brd_01jd0000000000000000000003".to_owned(),
            id: "iss_01jd0000000000000000000002".to_owned(),
            number: 8,
        },
        "brd_01jd0000000000000000000002",
        "actor",
        "key",
        Some(3),
    )
    .unwrap();
    TransferLock::new(
        identity,
        issue("iss_01jd0000000000000000000002", 8, 3),
        "brd_01jd0000000000000000000003",
        8,
        1_000,
    )
    .unwrap()
}

fn arrival(lock: &TransferLock) -> TransferArrival {
    let mut accepted = lock.issue.clone();
    accepted.number = 11;
    accepted.revision = 4;
    let receipt = TransferReceipt {
        transfer_id: lock.id.clone(),
        source: lock.identity.source.clone(),
        destination: IssueLocation {
            board: "brd_01jd0000000000000000000002".to_owned(),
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
fn transfer_decode_rejects_invalid_resource_ids() {
    let mut moved = arrival(&lock()).transfer;
    assert_eq!(transfer_from_proto(&transfer_to_proto(&moved)).unwrap(), moved);
    moved.destination_step_id = Some("review".into());
    assert!(transfer_from_proto(&transfer_to_proto(&moved)).is_err());
    moved.destination_step_id = None;
    moved.receipt.destination.id = "other".into();
    assert!(transfer_from_proto(&transfer_to_proto(&moved)).is_err());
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
    assert!(matches!(
        book.get("iss_01jd0000000000000000000001"),
        Err(IssueError::TransferLocked { .. })
    ));
    assert!(matches!(book.get("#7"), Err(IssueError::TransferLocked { .. })));

    let restored = Book::from_state(book.to_state()).unwrap();
    assert_eq!(restored.transfers.saga.lock(&lock.id), Some(&lock));
    assert!(matches!(
        restored.get("iss_01jd0000000000000000000001"),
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
    assert!(restored.get("iss_01jd0000000000000000000001").is_ok());
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn an_ambiguous_snapshot_is_rejected_and_replayed_from_the_stream() -> Result<()> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let board = "brd_01jd0000000000000000000063";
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
        .create_issue(board, &who, issue("iss_01jd0000000000000000000001", 1, 1).data, None)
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
    book.issues
        .get_mut("iss_01jd0000000000000000000001")
        .unwrap()
        .data
        .title = "Newer title".to_owned();

    let book = book.evolve(&event.ledger_event()).unwrap();
    assert_eq!(
        book.issues.get("iss_01jd0000000000000000000001").unwrap().data.title,
        "Newer title"
    );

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
            "sug_01jd0000000000000000000001".to_owned(),
            Suggestion {
                id: "sug_01jd0000000000000000000001".to_owned(),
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

#[cfg(feature = "test-support")]
#[tokio::test]
async fn concurrent_starts_append_one_lock_receipt() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let board = "brd_01jd0000000000000000000000";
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

#[test]
fn tenant_catalog_ids_are_required_on_replayed_assignments() {
    use board_domain::tenant_definitions::constants::{BUG_ID, PRIORITY_ID, URGENT_ID};
    let decode = |issue_type: &str, field: &str, value: FieldValue| {
        assignments_from_proto(&assignments_to_proto(&Assignments {
            issue_type: Some(issue_type.into()),
            fields: [(field.into(), value)].into(),
            ..Default::default()
        }))
    };
    assert!(decode(BUG_ID, PRIORITY_ID, FieldValue::SingleSelect(URGENT_ID.into())).is_ok());
    assert!(decode("bug", PRIORITY_ID, FieldValue::Text("ok".into())).is_err());
    assert!(decode(BUG_ID, "priority", FieldValue::Text("ok".into())).is_err());
    assert!(decode(BUG_ID, PRIORITY_ID, FieldValue::SingleSelect("p0".into())).is_err());
    assert!(
        decode(
            BUG_ID,
            PRIORITY_ID,
            FieldValue::MultiSelect([URGENT_ID.into(), "p1".into()].into())
        )
        .is_err()
    );
}
