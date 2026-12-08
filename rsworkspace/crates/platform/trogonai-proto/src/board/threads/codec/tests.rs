use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
};

use super::*;
use crate::board::threads::{
    ConnectorDeliveryActionCase, ConversationActionCase, TaskEventCase, TaskStatusCase, ThreadChangeCase,
};

fn labels(entries: &[(&str, &str)]) -> v1::Labels {
    v1::Labels {
        entries: entries
            .iter()
            .map(|(key, value)| v1::Label {
                key: (*key).to_owned(),
                value: (*value).to_owned(),
            })
            .collect(),
    }
}

fn string_set(values: &[&str]) -> v1::StringSet {
    v1::StringSet {
        values: values.iter().map(|value| (*value).to_owned()).collect(),
    }
}

fn message() -> v1::Message {
    v1::Message {
        id: "thr-1".to_owned(),
        author: "ada".to_owned(),
        no_sync: None,
        slack_origin: Default::default(),
        sync_import: Default::default(),
        mentioned_actors: v1::MentionedActors::default().into(),
        links: Vec::new(),
        reply_to: None,
        revision: 1,
        content: v1::Content {
            markdown: "hello".to_owned(),
            blocks: Vec::new(),
            attachments: Vec::new(),
        }
        .into(),
        labels: labels(&[("team", "core")]).into(),
        mentions: string_set(&["ada"]).into(),
    }
}

fn event(change: ThreadChangeCase) -> v1::ThreadEvent {
    v1::ThreadEvent {
        thread_id: "thr-1".to_owned(),
        channel: "dev".to_owned(),
        actor: "ada".to_owned(),
        actor_is_workload: Some(false),
        actor_profile: Default::default(),
        sync_from: Default::default(),
        connector_actor: Default::default(),
        change: v1::ThreadChange { change: Some(change) }.into(),
        message: message().into(),
        root_labels: labels(&[("team", "core")]).into(),
        task: Default::default(),
        receipt: Default::default(),
    }
}

fn assert_case(change: ThreadChangeCase, public_kind: &str) {
    let event = event(change);
    assert_eq!(event.kind(), public_kind);
    let event_type = event.event_type().unwrap();
    let encoded = EventEncode::encode(&event).unwrap();
    let decoded = <v1::ThreadEvent as EventDecode>::decode(EventData::new(event_type, &encoded))
        .unwrap()
        .into_decoded()
        .unwrap();
    assert_eq!(decoded, event);
    assert_eq!(decoded.kind(), public_kind);

    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/board/threads/codec/fixtures")
        .join(format!("{public_kind}.json"));
    let bytes = std::fs::read(fixture).unwrap();
    let legacy = <v1::ThreadEvent as EventDecode>::decode(EventData::new(public_kind, &bytes))
        .unwrap()
        .into_decoded()
        .expect("deployed thread event must participate in replay");
    let mut expected = event;
    if public_kind == "task.attached" {
        expected.task = v1::Task {
            status: v1::TaskStatus {
                state: Some(TaskStatusCase::Created(Box::default())),
            }
            .into(),
            needs: string_set(&["thr-2"]).into(),
            completed_needs: string_set(&[]).into(),
            ..Default::default()
        }
        .into();
    }
    assert_eq!(legacy, expected);
}

#[test]
fn every_thread_change_case_round_trips_with_its_public_kind() {
    assert_case(ThreadChangeCase::Posted(Box::default()), "message.posted");
    assert_case(ThreadChangeCase::Edited(Box::default()), "message.edited");
    assert_case(ThreadChangeCase::Linked(Box::default()), "message.linked");
    assert_case(ThreadChangeCase::Deleted(Box::default()), "message.deleted");
    assert_case(ThreadChangeCase::LabelsChanged(Box::default()), "labels.changed");
    assert_case(ThreadChangeCase::TaskCreated(Box::default()), "task.created");
    assert_case(ThreadChangeCase::TaskAttached(Box::default()), "task.attached");
}

fn connector_delivery(action: ConnectorDeliveryActionCase) -> v1::ConnectorDelivery {
    v1::ConnectorDelivery {
        owner: crate::board::v1::PrincipalId {
            value: "connector".to_owned(),
        }
        .into(),
        target: v1::ConnectorTarget {
            value: "delivery:destination".to_owned(),
        }
        .into(),
        action: Some(action),
    }
}

fn connector_delivery_change(action: ConnectorDeliveryActionCase) -> ThreadChangeCase {
    ThreadChangeCase::ConnectorDelivery(Box::new(v1::ConnectorDeliveryChange {
        delivery: connector_delivery(action).into(),
    }))
}

fn connector_copy() -> v1::ConnectorCopy {
    v1::ConnectorCopy {
        thread: v1::ConnectorTarget {
            value: "delivery:destination".to_owned(),
        }
        .into(),
        message: "external-message".to_owned(),
    }
}

fn connector_files() -> v1::ConnectorFiles {
    v1::ConnectorFiles {
        status: v1::connector_files::Status::Sent.into(),
        ids: vec!["file-1".to_owned()],
    }
}

#[test]
fn connector_delivery_cases_round_trip_with_their_public_kinds() {
    assert_case(
        connector_delivery_change(ConnectorDeliveryActionCase::Thread(Box::new(
            v1::ConnectorThreadDelivery {
                target_kind: v1::ConnectorTargetKind::Channel.into(),
                cause: v1::ConnectorSyncCause::Config.into(),
            },
        ))),
        "thread.synced",
    );
    assert_case(
        connector_delivery_change(ConnectorDeliveryActionCase::Message(Box::new(
            v1::ConnectorMessageDelivery {
                external: connector_copy().into(),
                files: connector_files().into(),
            },
        ))),
        "message.synced",
    );
    assert_case(
        connector_delivery_change(ConnectorDeliveryActionCase::Files(Box::new(
            v1::ConnectorFilesDelivery {
                files: connector_files().into(),
            },
        ))),
        "message.files_synced",
    );
    assert_case(
        connector_delivery_change(ConnectorDeliveryActionCase::Failed(Box::new(
            v1::ConnectorFailedDelivery {
                error: "delivery failed".to_owned(),
            },
        ))),
        "message.sync_failed",
    );
}

fn conversation_change(action: ConversationActionCase) -> ThreadChangeCase {
    ThreadChangeCase::Collaboration(Box::new(v1::CollaborationChange {
        action: v1::ConversationAction { action: Some(action) }.into(),
    }))
}

#[test]
fn collaboration_cases_round_trip_with_their_public_kinds() {
    assert_case(
        conversation_change(ConversationActionCase::Lock(Box::new(v1::ConversationLock {
            reason: Some("spam".to_owned()),
        }))),
        "conversation.locked",
    );
    assert_case(
        conversation_change(ConversationActionCase::Unlock(Box::default())),
        "conversation.unlocked",
    );
    assert_case(
        conversation_change(ConversationActionCase::Pin(Box::new(v1::ConversationPin {
            message: "thr-2".to_owned(),
        }))),
        "comment.pinned",
    );
    assert_case(
        conversation_change(ConversationActionCase::Unpin(Box::new(v1::ConversationUnpin {
            message: "thr-2".to_owned(),
        }))),
        "comment.unpinned",
    );
    assert_case(
        conversation_change(ConversationActionCase::AddReaction(Box::new(
            v1::ConversationAddReaction {
                message: "thr-2".to_owned(),
                content: "+1".to_owned(),
            },
        ))),
        "reaction.added",
    );
    assert_case(
        conversation_change(ConversationActionCase::RemoveReaction(Box::new(
            v1::ConversationRemoveReaction {
                message: "thr-2".to_owned(),
                content: "+1".to_owned(),
            },
        ))),
        "reaction.removed",
    );
}

fn task_change(event: TaskEventCase) -> ThreadChangeCase {
    ThreadChangeCase::Task(Box::new(v1::TaskChange {
        event: v1::TaskEvent { event: Some(event) }.into(),
    }))
}

#[test]
fn every_task_event_case_round_trips_with_its_public_kind() {
    assert_case(task_change(TaskEventCase::Ready(Box::default())), "task.ready");
    assert_case(
        task_change(TaskEventCase::Claimed(Box::new(v1::TaskClaimedEvent {
            lease: v1::Lease {
                holder: "ada".to_owned(),
                epoch: 1,
                expires_at_ms: 100,
            }
            .into(),
        }))),
        "task.claimed",
    );
    assert_case(
        task_change(TaskEventCase::Renewed(Box::new(v1::TaskRenewedEvent {
            expires_at_ms: 200,
        }))),
        "task.renewed",
    );
    assert_case(task_change(TaskEventCase::Released(Box::default())), "task.released");
    assert_case(task_change(TaskEventCase::Completed(Box::default())), "task.completed");
    assert_case(
        task_change(TaskEventCase::Failed(Box::new(v1::TaskFailedEvent {
            reason: "failed".to_owned(),
        }))),
        "task.failed",
    );
    assert_case(
        task_change(TaskEventCase::Blocked(Box::new(v1::TaskBlockedEvent {
            reason: "blocked".to_owned(),
        }))),
        "task.blocked",
    );
    assert_case(task_change(TaskEventCase::Unblocked(Box::default())), "task.unblocked");
    assert_case(task_change(TaskEventCase::Canceled(Box::default())), "task.canceled");
    assert_case(task_change(TaskEventCase::Reopened(Box::default())), "task.reopened");
    assert_case(
        task_change(TaskEventCase::Assigned(Box::new(v1::TaskAssignedEvent {
            assignee: Some("worker".to_owned()),
        }))),
        "task.assigned",
    );
    assert_case(
        task_change(TaskEventCase::NeedsChanged(Box::new(v1::TaskNeedsChangedEvent {
            needs: string_set(&["thr-2"]).into(),
            completed: string_set(&["thr-2"]).into(),
        }))),
        "task.needs_changed",
    );
    assert_case(task_change(TaskEventCase::Expired(Box::default())), "task.expired");
}

#[test]
fn event_codec_rejects_missing_change() {
    let event = v1::ThreadEvent::default();
    assert!(matches!(
        EventEncode::encode(&event),
        Err(ThreadEventPayloadError::MissingEvent)
    ));
    assert!(matches!(event.event_type(), Err(ThreadEventPayloadError::MissingEvent)));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::ThreadEvent as EventDecode>::decode(EventData::new("trogonai.board.threads.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    let event_type = <v1::PostedChange as buffa::MessageName>::FULL_NAME;
    assert!(matches!(
        <v1::ThreadEvent as EventDecode>::decode(EventData::new(event_type, b"\0")),
        Err(ThreadEventPayloadError::Decode(_))
    ));
}

#[test]
fn event_decode_rejects_type_mismatch() {
    let event = event(ThreadChangeCase::Posted(Box::default()));
    let encoded = EventEncode::encode(&event).unwrap();
    let wrong_type = <v1::DeletedChange as buffa::MessageName>::FULL_NAME;
    assert!(matches!(
        <v1::ThreadEvent as EventDecode>::decode(EventData::new(wrong_type, &encoded)),
        Err(ThreadEventPayloadError::TypeMismatch)
    ));
}

#[test]
fn effective_labels_merge_message_then_root_labels() {
    let mut event = event(ThreadChangeCase::Posted(Box::default()));
    event.message = message().into();
    if let Some(message) = event.message.as_option_mut() {
        message.labels = labels(&[("message", "yes"), ("shared", "message")]).into();
    }
    event.root_labels = labels(&[("root", "yes"), ("shared", "root")]).into();
    let effective = event.effective_labels();
    assert_eq!(effective.get("message").map(String::as_str), Some("yes"));
    assert_eq!(effective.get("root").map(String::as_str), Some("yes"));
    assert_eq!(effective.get("shared").map(String::as_str), Some("root"));
}

fn task() -> v1::Task {
    v1::Task {
        lease_is_workload: Some(true),
        completion: v1::WorkCompletion {
            actor: "worker".to_owned(),
            workload: true,
            epoch: 2,
            disposition: v1::WorkDisposition::ExecutionCompleted.into(),
        }
        .into(),
        claim_token_hash: Some(vec![7; 32]),
        result: Some("done".to_owned()),
        cancel_reason: None,
        block_kind: Some("review".to_owned()),
        status: v1::TaskStatus {
            state: Some(TaskStatusCase::Claimed(Box::new(v1::TaskStatusClaimed {
                lease: v1::Lease {
                    holder: "worker".to_owned(),
                    epoch: 2,
                    expires_at_ms: 500,
                }
                .into(),
            }))),
        }
        .into(),
        attempts: 2,
        workload_only: true,
        assignee: Some("worker".to_owned()),
        needs: string_set(&["thr-2"]).into(),
        completed_needs: string_set(&["thr-2"]).into(),
        observed_positions: [("thr-2".to_owned(), 42)].into_iter().collect(),
    }
}

fn full_state() -> state_v1::ThreadStateSnapshot {
    state_v1::ThreadStateSnapshot {
        transfer_fence: None,
        task_quarantine: Default::default(),
        closed_transfer_fences: Vec::new(),
        declined_transfer_fences: Vec::new(),
        connector_delivery: v1::ConnectorDeliveryState {
            owners: vec![v1::ConnectorOwnerDeliveryState {
                owner: crate::board::v1::PrincipalId {
                    value: "connector".to_owned(),
                }
                .into(),
                targets: vec![v1::ConnectorTargetStateEntry {
                    target: v1::ConnectorTarget {
                        value: "delivery:destination".to_owned(),
                    }
                    .into(),
                    state: v1::ConnectorTargetState {
                        kind: v1::ConnectorTargetKind::Thread.into(),
                        cause: v1::ConnectorSyncCause::Request.into(),
                    }
                    .into(),
                }],
                external: vec![v1::ConnectorExternalEntry {
                    target: v1::ConnectorTarget {
                        value: "delivery:destination".to_owned(),
                    }
                    .into(),
                    external: v1::ConnectorTarget {
                        value: "delivery:external".to_owned(),
                    }
                    .into(),
                }],
                messages: vec![v1::ConnectorMessageCopies {
                    message_id: "thr-1".to_owned(),
                    copies: vec![v1::ConnectorCopyStateEntry {
                        target: v1::ConnectorTarget {
                            value: "delivery:destination".to_owned(),
                        }
                        .into(),
                        state: v1::ConnectorCopyState {
                            message_receipt: v1::ConnectorMessageReceipt {
                                external: connector_copy().into(),
                                files: connector_files().into(),
                            }
                            .into(),
                            file_receipt: connector_files().into(),
                            failed_receipt: Some("failed".to_owned()),
                            external: connector_copy().into(),
                            files: connector_files().into(),
                            error: Some("failed".to_owned()),
                        }
                        .into(),
                    }],
                }],
            }],
        }
        .into(),
        conversation: v1::Conversation {
            locked: true,
            lock_reason: Some("spam".to_owned()),
            pinned: vec!["thr-2".to_owned()],
            reactions: vec![v1::MessageReactions {
                message_id: "thr-1".to_owned(),
                reactions: vec![v1::ReactionEntry {
                    content: "+1".to_owned(),
                    actors: string_set(&["ada", "grace"]).into(),
                }],
            }],
        }
        .into(),
        thread_id: Some("thr-1".to_owned()),
        channel: Some("dev".to_owned()),
        messages: vec![state_v1::MessageEntry {
            id: "thr-1".to_owned(),
            message: message().into(),
        }],
        message_order: vec!["thr-1".to_owned()],
        task: task().into(),
        receipts: vec![state_v1::ActorReceipts {
            actor: "ada".to_owned(),
            entries: vec![state_v1::ReceiptEntry {
                key: "request-1".to_owned(),
                receipt: v1::Receipt {
                    key: "request-1".to_owned(),
                    actor_is_workload: Some(false),
                    fingerprint: vec![3; 32],
                    message_id: "thr-1".to_owned(),
                    revision: 1,
                }
                .into(),
            }],
        }],
    }
}

#[test]
fn state_snapshot_round_trips_all_thread_values() {
    let state = full_state();
    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::ThreadStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();
    assert_eq!(decoded.task.observed_positions.get("thr-2"), Some(&42));
    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_type_uses_generated_full_name() {
    assert_eq!(
        <state_v1::ThreadStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::ThreadStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(<state_v1::ThreadStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err());
}

#[test]
fn state_snapshot_rejects_type_mismatch() {
    let state = full_state();
    let encoded = EncodedSnapshot::new(
        "trogonai.board.threads.state.v1.WrongSnapshot",
        StreamPosition::try_new(7).unwrap(),
        state.encode_to_vec(),
    );
    assert!(matches!(
        decode_snapshot::<state_v1::ThreadStateSnapshot>(encoded),
        Err(trogon_decider_runtime::snapshot::SnapshotDecodeError::UnexpectedType { .. })
    ));
}
