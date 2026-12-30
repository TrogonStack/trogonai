use trogonai_board_threads_proto::threads::v1::{
    __buffa::oneof::attachment::Source, Attachment, AttachmentLinked, AttachmentUnavailable, Content, Message, Receipt,
    Task, TaskChange, TaskCompletedEvent, TaskEvent, TaskOutputIntent, ThreadChange, TransferFenceAcquired,
    TransferFenceDeclined, TransferFenceReleased,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::ClaimCheck;

use super::*;

fn event(change: ThreadChangeCase) -> ThreadEvent {
    ThreadEvent {
        thread_id: "thr_1".into(),
        change: ThreadChange { change: Some(change) }.into(),
        ..Default::default()
    }
}

fn redacted_change(change: impl Into<ThreadChangeCase>) -> ThreadChangeCase {
    RedactedThreadEvent::from(event(change.into()))
        .into_inner()
        .change
        .into_option()
        .and_then(|change| change.change)
        .unwrap()
}

#[test]
fn transfer_fences_lose_their_transfer_id() {
    let transfer_id = String::from("transfer");
    let changes: [ThreadChangeCase; 3] = [
        TransferFenceAcquired {
            transfer_id: transfer_id.clone(),
        }
        .into(),
        TransferFenceReleased {
            transfer_id: transfer_id.clone(),
        }
        .into(),
        TransferFenceDeclined {
            transfer_id,
            ..Default::default()
        }
        .into(),
    ];
    for change in changes {
        let kept = match redacted_change(change) {
            ThreadChangeCase::TransferFenceAcquired(fence) => fence.transfer_id,
            ThreadChangeCase::TransferFenceReleased(fence) => fence.transfer_id,
            ThreadChangeCase::TransferFenceDeclined(fence) => fence.transfer_id,
            other => panic!("expected a transfer fence, got {other:?}"),
        };
        assert_eq!(kept, "");
    }
}

#[test]
fn attachment_outcomes_lose_their_import_and_storage() {
    let ThreadChangeCase::AttachmentLinked(linked) = redacted_change(AttachmentLinked {
        attachment: "att_1".into(),
        file_import_id: "import".into(),
        claim_check: ClaimCheck::default().into(),
        ..Default::default()
    }) else {
        panic!("expected a linked attachment");
    };
    assert_eq!(linked.attachment, "att_1");
    assert!(linked.file_import_id.is_empty() && linked.claim_check.is_unset());

    let ThreadChangeCase::AttachmentUnavailable(unavailable) = redacted_change(AttachmentUnavailable {
        attachment: "att_1".into(),
        file_import_id: "import".into(),
        retryable: true,
        ..Default::default()
    }) else {
        panic!("expected an unavailable attachment");
    };
    assert!(unavailable.file_import_id.is_empty() && unavailable.retryable);
}

#[test]
fn tasks_and_messages_lose_their_private_fields() {
    let mut stored = event(ThreadChangeCase::Task(Box::new(TaskChange {
        event: TaskEvent {
            event: Some(
                TaskCompletedEvent {
                    outputs: TaskOutputIntent::default().into(),
                }
                .into(),
            ),
        }
        .into(),
    })));
    stored.receipt = Receipt::default().into();
    stored.task = Task {
        claim_token_hash: Some(b"hash".to_vec()),
        observed_positions: [("thr_2".to_owned(), 42)].into_iter().collect(),
        attempts: 2,
        ..Default::default()
    }
    .into();
    stored.message = Message {
        content: Content {
            attachments: vec![Attachment {
                id: "att_1".into(),
                source: Some(Source::Provider(Box::default())),
                uploader: trogonai_board_proto::v1::Principal::default().into(),
                settled_attempt: 3,
                ..Default::default()
            }],
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
    .into();

    // Decoding a payload redacts too, so no route builds an event that skips it.
    let decoded: RedactedThreadEvent = serde_json::from_value(serde_json::to_value(&stored).unwrap()).unwrap();
    for mut visible in [RedactedThreadEvent::from(stored).into_inner(), decoded.into_inner()] {
        assert!(visible.receipt.is_unset() && visible.completed_mut().unwrap().outputs.is_unset());
        assert_eq!(visible.task.attempts, 2);
        assert!(visible.task.claim_token_hash.is_none() && visible.task.observed_positions.is_empty());
        let attachment = &visible.message.content.attachments[0];
        assert_eq!((attachment.id.as_str(), attachment.settled_attempt), ("att_1", 3));
        assert!(attachment.source.is_none() && attachment.uploader.is_unset());
    }
}
