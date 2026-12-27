use buffa::Message;
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
    snapshot::{EncodedSnapshot, SnapshotDecodeError, decode_snapshot},
};

use super::*;
use crate::r#gen::trogonai::board::board::v1 as board_v1;
use crate::r#gen::trogonai::board::issues::v1::{
    close_reason, definition, field_rule, field_value, issue_status, suggestion_action,
};

fn channel(path: &str) -> board_v1::ChannelPath {
    board_v1::ChannelPath { value: path.to_owned() }
}

fn principal(id: &str) -> board_v1::Principal {
    board_v1::Principal {
        kind: Some(board_v1::__buffa::oneof::principal::Kind::Person(Box::new(
            board_v1::PrincipalId { value: id.to_owned() },
        ))),
    }
}

fn field_value(value: field_value::Value) -> v1::FieldValue {
    v1::FieldValue { value: Some(value) }
}

fn field_entry(name: &str, value: field_value::Value) -> v1::FieldEntry {
    v1::FieldEntry {
        name: name.to_owned(),
        value: field_value(value).into(),
    }
}

fn issue() -> v1::Issue {
    v1::Issue {
        silent_mentions: vec!["ada".to_owned()],
        attachments: vec![v1::Attachment {
            number: 1,
            name: "trace.log".to_owned(),
            size: 42,
        }],
        attachment_origin: Some("board-1".to_owned()),
        id: "iss_01hzy6m6w2x8v4k9n3q7r5t8bc".to_owned(),
        number: 7,
        revision: 3,
        pinned: true,
        author: "user-1".to_owned(),
        created_at_ms: 10,
        updated_at_ms: 20,
        reopened_at_ms: Some(15),
        data: v1::IssueData {
            tenant: v1::Assignments {
                issue_type: Some("def_00000000000000000000000007".to_owned()),
                fields: vec![field_entry(
                    "def_00000000000000000000000008",
                    field_value::Value::Text("tenant value".to_owned()),
                )],
            }
            .into(),
            channel: channel("engineering").into(),
            title: "Ship the decider".to_owned(),
            body: "Preserve the journal contract.".to_owned(),
            status: v1::IssueStatus {
                status: Some(issue_status::Status::InProgress(Box::default())),
            }
            .into(),
            assignees: vec!["user-2".to_owned()],
            labels: vec!["bug".to_owned()],
            issue_type: Some("bug".to_owned()),
            milestone: Some("v1".to_owned()),
            fields: vec![
                field_entry("estimate", field_value::Value::Number(3.5)),
                field_entry(
                    "options",
                    field_value::Value::MultiSelect(Box::new(v1::StringList {
                        values: vec!["a".to_owned(), "b".to_owned()],
                    })),
                ),
            ],
        }
        .into(),
        workflow_step_id: None,
        started_at_ms: None,
    }
}

fn receipt() -> v1::Receipt {
    v1::Receipt {
        key: "request-1".to_owned(),
        fingerprint: vec![7; 32],
    }
}

fn applied() -> v1::Applied {
    v1::Applied {
        fingerprint: vec![9; 32],
        issue_id: "iss_01hzy6m6w2x8v4k9n3q7r5t8bc".to_owned(),
        revision: 3,
    }
}

fn mutation() -> v1::IssueMutation {
    v1::IssueMutation {
        status_change: v1::StatusChange {
            from: Some(v1::StatusDescriptor {
                id: 2,
                name: "Todo".to_owned(),
                category: "planned".to_owned(),
            })
            .into(),
            to: v1::StatusDescriptor {
                id: 3,
                name: "In progress".to_owned(),
                category: "started".to_owned(),
            }
            .into(),
            previous_state: Some("open".to_owned()),
            previous_state_reason: Some(v1::PreviousReason { from: None }).into(),
            from_step: Default::default(),
            to_step: Default::default(),
        }
        .into(),
        work: v1::LinkedWork {
            issue_id: "iss_01hzy6m6w2x8v4k9n3q7r5t8bc".to_owned(),
            task_id: "tsk_01hzy6m6w2x8v4k9n3q7r5t8bd".to_owned(),
            kind: v1::WorkKind::Execution.into(),
            closes_issue: true,
            assignee: principal("user-2").into(),
            assignee_actor: "user-2".to_owned(),
            state: v1::WorkState::Active.into(),
            requested_by: "user-1".to_owned(),
            issue_revision: 3,
            completed_epoch: Some(1),
        }
        .into(),
        approval: v1::SuggestionEvent {
            suggestion: suggestion().into(),
            receipt: Some(receipt()).into(),
        }
        .into(),
        duplicate_change: v1::DuplicateChange {
            previous_issue_id: Some("old".to_owned()),
            current_issue_id: Some("new".to_owned()),
        }
        .into(),
        uploads: vec![v1::Upload {
            name: "trace.log".to_owned(),
            content: vec![1, 2, 3],
        }],
        issue: issue().into(),
        actor: "user-1".to_owned(),
        receipt: Some(receipt()).into(),
        triage: Default::default(),
    }
}

fn catalog_entry() -> v1::CatalogEntry {
    v1::CatalogEntry {
        id: "field-1".to_owned(),
        name: "Severity".to_owned(),
        description: "Issue severity".to_owned(),
        definition: v1::Definition {
            definition: Some(definition::Definition::Field(Box::new(v1::FieldDefinition {
                rule: v1::FieldRule {
                    rule: Some(field_rule::Rule::SingleSelect(Box::new(v1::OptionsRule {
                        options: vec!["high".to_owned(), "low".to_owned()],
                    }))),
                }
                .into(),
            }))),
        }
        .into(),
        revision: 2,
    }
}

fn catalog_event() -> v1::CatalogEvent {
    v1::CatalogEvent {
        actor: Some("user-1".to_owned()),
        id: "field-1".to_owned(),
        revision: 2,
        entry: Some(catalog_entry()).into(),
        at_ms: 20,
    }
}

fn suggestion() -> v1::Suggestion {
    v1::Suggestion {
        id: "suggestion-1".to_owned(),
        issue_id: "iss_01hzy6m6w2x8v4k9n3q7r5t8bc".to_owned(),
        actor_id: "user-1".to_owned(),
        proposal: v1::Proposal {
            action: v1::SuggestionAction {
                action: Some(suggestion_action::Action::CloseIssue(Box::new(
                    v1::suggestion_action::CloseIssue {
                        reason: v1::CloseReason {
                            reason: Some(close_reason::Reason::Completed(Box::default())),
                        }
                        .into(),
                    },
                ))),
            }
            .into(),
            confidence: Some(v1::SuggestionConfidence::High.into()),
            rationale: Some("Work is finished".to_owned()),
        }
        .into(),
        created_at_ms: 10,
        state: v1::SuggestionState::Pending.into(),
        resolved_by: Some("user-2".to_owned()),
        resolved_at_ms: Some(20),
        issue_event_revision: Some(3),
    }
}

fn suggestion_event() -> v1::SuggestionEvent {
    v1::SuggestionEvent {
        suggestion: suggestion().into(),
        receipt: Some(receipt()).into(),
    }
}

fn transferred_suggestion() -> v1::TransferredSuggestion {
    v1::TransferredSuggestion {
        suggestion: suggestion().into(),
        retry: Some(v1::SuggestionRetry {
            actor: "user-1".to_owned(),
            receipt: receipt().into(),
        })
        .into(),
    }
}

fn transfer() -> v1::Transfer {
    v1::Transfer {
        receipt: v1::TransferReceipt {
            transfer_id: TRANSFER_ID.to_owned(),
            source: v1::IssueLocation {
                board: "board-1".to_owned(),
                id: "iss_01hzy6m6w2x8v4k9n3q7r5t8bc".to_owned(),
                number: 7,
            }
            .into(),
            destination: v1::IssueLocation {
                board: "board-2".to_owned(),
                id: "iss_01hzy6m6w2x8v4k9n3q7r5t8bc".to_owned(),
                number: 9,
            }
            .into(),
            revision: 4,
        }
        .into(),
        home: "board-1".to_owned(),
        home_number: 7,
        channel: channel("engineering").into(),
        actor: "user-1".to_owned(),
        key: "transfer-1".to_owned(),
        expected: Some(3),
        destination_step_id: None,
    }
}

const TRANSFER_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn transfer_identity() -> v1::TransferIdentity {
    v1::TransferIdentity {
        source: v1::IssueLocation {
            board: "board-1".to_owned(),
            id: "iss_01hzy6m6w2x8v4k9n3q7r5t8bc".to_owned(),
            number: 7,
        }
        .into(),
        destination_board: "board-2".to_owned(),
        actor: "user-1".to_owned(),
        key: "transfer-1".to_owned(),
        expected: Some(3),
    }
}

fn transfer_lock() -> v1::TransferLock {
    v1::TransferLock {
        transfer_id: TRANSFER_ID.to_owned(),
        identity: transfer_identity().into(),
        issue: issue().into(),
        home: "board-1".to_owned(),
        home_number: 7,
        deadline_ms: 1_000,
        destination_step_id: None,
    }
}

fn transfer_arrival() -> v1::TransferArrival {
    let mut accepted = issue();
    accepted.number = 9;
    accepted.revision = 4;
    v1::TransferArrival {
        transfer: transfer().into(),
        issue: accepted.into(),
    }
}

fn transfer_rejection() -> v1::TransferRejection {
    v1::TransferRejection {
        deadline_evidence: Default::default(),
        transfer_id: TRANSFER_ID.to_owned(),
        identity: transfer_identity().into(),
        reason: "destination conflict".to_owned(),
    }
}

fn deleted_issue() -> v1::DeletedIssue {
    v1::DeletedIssue {
        id: "iss_01hzy6m6w2x8v4k9n3q7r5t8bc".to_owned(),
        number: 7,
        revision: 4,
        channel: channel("engineering").into(),
        actor: "user-1".to_owned(),
        principal: principal("user-1").into(),
        deleted_at_ms: 30,
    }
}

fn catalog() -> v1::Catalog {
    v1::Catalog {
        entries: vec![v1::CatalogEntryEntry {
            id: "field-1".to_owned(),
            entry: catalog_entry().into(),
        }],
        managed: vec![v1::CatalogKind::Field.into()],
        revisions: vec![v1::CatalogRevisionEntry {
            id: "field-1".to_owned(),
            revision: 2,
        }],
    }
}

fn full_state() -> state_v1::IssueBookState {
    state_v1::IssueBookState {
        root_attempts: Vec::new(),
        issues: vec![state_v1::IssueEntry {
            issue_id: issue().id.clone(),
            issue: issue().into(),
        }],
        numbers: vec![state_v1::NumberEntry {
            number: 7,
            issue_id: issue().id.clone(),
        }],
        deleted: vec![state_v1::DeletedIssueEntry {
            issue_id: deleted_issue().id.clone(),
            deleted: deleted_issue().into(),
        }],
        work: vec![state_v1::WorkEntry {
            task_id: "tsk_01hzy6m6w2x8v4k9n3q7r5t8bd".to_owned(),
            links: vec![state_v1::WorkLinkEntry {
                issue_id: issue().id.clone(),
                work: mutation().work.into_option().unwrap().into(),
            }],
        }],
        transfers: state_v1::TransferState {
            aliases: vec![state_v1::AliasEntry {
                number: 7,
                issue_id: issue().id.clone(),
            }],
            moved: vec![state_v1::TransferEntry {
                issue_id: issue().id.clone(),
                transfer: transfer().into(),
            }],
            receipts: vec![state_v1::ActorTransfersEntry {
                actor: "user-1".to_owned(),
                receipts: vec![state_v1::TransferReceiptEntry {
                    key: "transfer-1".to_owned(),
                    transfer: transfer().into(),
                }],
            }],
            locks: vec![transfer_lock()],
            decisions: vec![state_v1::TransferDecisionEntry {
                id: TRANSFER_ID.to_owned(),
                decision: v1::TransferDecision {
                    decision: Some(v1::__buffa::oneof::transfer_decision::Decision::Accepted(Box::new(
                        transfer_arrival(),
                    ))),
                }
                .into(),
            }],
            completions: vec![state_v1::TransferCompletionEntry {
                id: TRANSFER_ID.to_owned(),
                completion: v1::TransferCompletion {
                    completion: Some(v1::__buffa::oneof::transfer_completion::Completion::Unlocked(Box::new(
                        transfer_rejection(),
                    ))),
                }
                .into(),
            }],
            requests: vec![v1::TransferRequestEntry {
                actor: "user-1".to_owned(),
                key: "transfer-1".to_owned(),
                transfer_id: TRANSFER_ID.to_owned(),
            }],
        }
        .into(),
        suggestions: state_v1::SuggestionState {
            by_issue: vec![state_v1::IssueSuggestionsEntry {
                issue_id: issue().id.clone(),
                suggestions: vec![state_v1::SuggestionEntry {
                    id: suggestion().id.clone(),
                    suggestion: suggestion().into(),
                }],
            }],
            receipts: vec![state_v1::IssueSuggestionReceiptsEntry {
                issue_id: issue().id.clone(),
                actors: vec![state_v1::ActorSuggestionReceiptsEntry {
                    actor: "user-1".to_owned(),
                    receipts: vec![state_v1::SuggestionReceiptEntry {
                        key: "request-1".to_owned(),
                        receipt: state_v1::SuggestionReceipt {
                            receipt: receipt().into(),
                            suggestion: suggestion().into(),
                        }
                        .into(),
                    }],
                }],
            }],
        }
        .into(),
        catalog: catalog().into(),
        receipts: vec![state_v1::ActorReceiptsEntry {
            actor: "user-1".to_owned(),
            receipts: vec![state_v1::AppliedReceiptEntry {
                key: "request-1".to_owned(),
                applied: applied().into(),
            }],
        }],
        workflow: Default::default(),
        triage_entries: vec![],
    }
}

fn decode(event_type: &str, payload: &[u8]) -> v1::IssueBookEvent {
    <v1::IssueBookEvent as EventDecode>::decode(EventData::new(event_type, payload))
        .unwrap()
        .into_decoded()
        .unwrap()
}

fn assert_case(case: IssueBookEventCase, public_kind: &str) {
    let event = v1::IssueBookEvent {
        event: Some(case.clone()),
    };

    assert_eq!(event.kind(), public_kind);
    assert_eq!(event.event_type().unwrap(), public_kind);

    let encoded = EventEncode::encode(&event).unwrap();
    assert_eq!(decode(public_kind, &encoded).event, Some(case));
}

#[test]
fn every_issue_book_event_case_round_trips_with_its_public_kind() {
    assert_case(
        v1::IssueCreated {
            root_attempt_id: None,
            event: mutation().into(),
        }
        .into(),
        "issue.created",
    );
    assert_case(
        v1::IssueUpdated {
            event: mutation().into(),
        }
        .into(),
        "issue.updated",
    );
    assert_case(
        v1::IssueClosed {
            event: mutation().into(),
        }
        .into(),
        "issue.closed",
    );
    assert_case(
        v1::IssueReopened {
            event: mutation().into(),
        }
        .into(),
        "issue.reopened",
    );
    assert_case(
        v1::IssueStatusChanged {
            event: mutation().into(),
        }
        .into(),
        "issue.status_changed",
    );
    assert_case(
        v1::IssueDeleted {
            deleted: deleted_issue().into(),
        }
        .into(),
        "issue.deleted",
    );
    assert_case(
        v1::SuggestionChanged {
            event: suggestion_event().into(),
        }
        .into(),
        "issue.suggestion_changed",
    );
    assert_case(
        v1::SuggestionTransferred {
            suggestion: transferred_suggestion().into(),
        }
        .into(),
        "issue.suggestion_transferred",
    );
    assert_case(
        v1::IssueTransferredOut {
            transfer: transfer().into(),
        }
        .into(),
        "issue.transferred_out",
    );
    assert_case(
        v1::IssueTransferredIn {
            transfer: transfer().into(),
            issue: issue().into(),
        }
        .into(),
        "issue.transferred_in",
    );
    assert_case(
        v1::IssueMetadataChanged {
            event: catalog_event().into(),
        }
        .into(),
        "issue.metadata_changed",
    );
    assert_case(
        v1::IssueTransferLocked {
            lock: transfer_lock().into(),
        }
        .into(),
        "issue.transfer_locked",
    );
    assert_case(
        v1::IssueTransferRejected {
            rejection: transfer_rejection().into(),
        }
        .into(),
        "issue.transfer_rejected",
    );
    assert_case(
        v1::IssueTransferUnlocked {
            rejection: transfer_rejection().into(),
        }
        .into(),
        "issue.transfer_unlocked",
    );
    assert_case(
        v1::TriageChanged {
            entry: v1::TriageEntry {
                id: "tre_1".to_owned(),
                issue_id: issue().id,
                revision: 1,
                form_id: "intake".to_owned(),
                form_revision: 1,
                submission_id: Some("submission-1".to_owned()),
                rule_id: Some("billing".to_owned()),
                requested_reviewer: Some("reviewer".to_owned()),
                reviewer: Some("reviewer".to_owned()),
                state: "pending".to_owned(),
                snoozed_until_ms: None,
                created_at_ms: 1,
                updated_at_ms: 1,
                decision: Default::default(),
            }
            .into(),
        }
        .into(),
        "issue.triage_changed",
    );
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::IssueBookEvent::default();

    assert_eq!(event.kind(), "");
    assert!(matches!(
        EventEncode::encode(&event),
        Err(IssueBookEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(IssueBookEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::IssueBookEvent as EventDecode>::decode(EventData::new("trogonai.board.issues.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::IssueBookEvent as EventDecode>::decode(EventData::new("issue.created", b"\0")),
        Err(IssueBookEventPayloadError::Decode(_))
    ));
}

#[test]
fn transfer_content_records_round_trip_as_typed_payloads() {
    let state = v1::TransferContentState {
        transfer_id: TRANSFER_ID.to_owned(),
        revision: 7,
        phase: v1::TransferContentPhase::Prepared,
    };
    let encoded = EventEncode::encode(&state).unwrap();
    assert_eq!(EventType::event_type(&state).unwrap(), "issue.transfer_content");
    assert_eq!(
        <v1::TransferContentState as EventDecode>::decode(EventData::new("issue.transfer_content", &encoded))
            .unwrap()
            .into_decoded(),
        Some(state)
    );

    let fence = v1::TransferContentFence {
        transfer_id: TRANSFER_ID.to_owned(),
    };
    let encoded = EventEncode::encode(&fence).unwrap();
    assert_eq!(EventType::event_type(&fence).unwrap(), "issue.transfer_fence");
    assert_eq!(
        <v1::TransferContentFence as EventDecode>::decode(EventData::new("issue.transfer_fence", &encoded))
            .unwrap()
            .into_decoded(),
        Some(fence)
    );

    let uploads = v1::TransferContentUploads {
        transfer_id: TRANSFER_ID.to_owned(),
        revision: 7,
        uploads: vec![v1::Upload {
            name: "large.bin".to_owned(),
            content: vec![0x80, 0xff, 0x81],
        }],
    };
    let encoded = EventEncode::encode(&uploads).unwrap();
    assert_eq!(EventType::event_type(&uploads).unwrap(), "issue.attachment_content");
    assert_eq!(
        <v1::TransferContentUploads as EventDecode>::decode(EventData::new("issue.attachment_content", &encoded))
            .unwrap()
            .into_decoded(),
        Some(uploads)
    );
}

#[test]
fn transfer_content_codecs_reject_json_and_wrong_event_types() {
    assert!(matches!(
        <v1::TransferContentState as EventDecode>::decode(EventData::new(
            "issue.transfer_content",
            br#"{"transfer_id":"old","revision":1,"phase":"prepared"}"#
        )),
        Err(TransferContentPayloadError::Decode(_))
    ));
    assert!(matches!(
        <v1::TransferContentState as EventDecode>::decode(EventData::new("issue.transfer_fence", b"\0")),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn state_snapshot_round_trips_all_issue_book_values() {
    let state = full_state();

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::IssueBookState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_type_preserves_the_existing_journal_name() {
    assert_eq!(
        <state_v1::IssueBookState as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        "board.issue_book.v1"
    );
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(<state_v1::IssueBookState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err());
}

#[test]
fn state_snapshot_rejects_type_mismatch() {
    let state = full_state();
    let encoded = EncodedSnapshot::new(
        "trogonai.board.issues.state.v1.WrongSnapshot",
        StreamPosition::try_new(7).unwrap(),
        state.encode_to_vec(),
    );

    assert!(matches!(
        decode_snapshot::<state_v1::IssueBookState>(encoded),
        Err(SnapshotDecodeError::UnexpectedType { .. })
    ));
}

#[test]
fn generated_packages_register_their_any_types() {
    let mut registry = buffa::type_registry::TypeRegistry::new();

    v1::register_types(&mut registry);
    state_v1::register_types(&mut registry);
}
