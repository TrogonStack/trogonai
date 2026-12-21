use std::collections::BTreeSet;

use board_domain::task::{TaskCommand, TaskExt};
use serde_json::{Value, json};

use super::*;
use crate::feed::FeedPayload;

fn message() -> v1::Message {
    v1::Message {
        id: "msg-1".into(),
        author: "ada".into(),
        no_sync: Some(false),
        revision: 1,
        content: v1::Content {
            markdown: "hello".into(),
            blocks: Vec::new(),
            attachments: Vec::new(),
        }
        .into(),
        labels: v1::Labels {
            entries: vec![v1::Label {
                key: "project".into(),
                value: "board".into(),
            }],
        }
        .into(),
        mentions: v1::StringSet {
            values: vec!["grace".into()],
        }
        .into(),
        ..Default::default()
    }
}

fn event(change: v1::ThreadChange, task: Option<v1::Task>) -> v1::ThreadEvent {
    v1::ThreadEvent {
        thread_id: "thr-1".into(),
        channel: "dev".into(),
        actor: "ada".into(),
        actor_is_workload: Some(false),
        actor_profile: v1::ActorProfile {
            name: "Ada".into(),
            avatar: None,
            workflow_repository: None,
            workflow_repository_id: None,
        }
        .into(),
        change: change.into(),
        message: message().into(),
        root_labels: v1::Labels {
            entries: vec![v1::Label {
                key: "root".into(),
                value: "yes".into(),
            }],
        }
        .into(),
        task: task.into(),
        ..Default::default()
    }
}

fn claimed_task() -> (v1::Task, v1::TaskEvent) {
    let mut task = v1::Task::create(BTreeSet::new());
    let events = task.decide(&TaskCommand::Claim { lease_ms: 5000 }, "ada", 10).unwrap();
    task.apply(&events[0]);
    (task, events[0].clone())
}

fn assert_old_shape(event: v1::ThreadEvent, expected: &str) {
    let expected: Value = serde_json::from_str(expected).unwrap();
    let payload = FeedPayload::Thread(Box::new(event));
    let encoded = serde_json::to_value(&payload).unwrap();
    assert_eq!(encoded, json!({"aggregate": "thread", "event": expected}));

    let decoded: FeedPayload = serde_json::from_value(encoded).unwrap();
    let FeedPayload::Thread(decoded) = decoded else {
        panic!("expected thread payload");
    };
    assert_eq!(
        serde_json::to_value(FeedPayload::Thread(decoded)).unwrap()["event"],
        expected
    );
}

#[test]
fn posted_matches_pre_migration_shape() {
    assert_old_shape(
        event(
            v1::ThreadChange {
                change: Some(ThreadChangeCase::Posted(Box::default())),
            },
            None,
        ),
        r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":"posted","message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":null,"receipt":null}"#,
    );
}

#[test]
fn task_created_matches_pre_migration_shape() {
    let (task, _) = claimed_task();
    assert_old_shape(
        event(
            v1::ThreadChange {
                change: Some(ThreadChangeCase::TaskCreated(Box::default())),
            },
            Some(task),
        ),
        r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":"task_created","message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":{"status":{"state":"claimed","lease":{"holder":"ada","epoch":1,"expires_at_ms":5010}},"attempts":1,"workload_only":false,"assignee":null,"needs":[],"completed_needs":[]},"receipt":null}"#,
    );
}

#[test]
fn task_claimed_matches_pre_migration_shape() {
    let (task, claimed) = claimed_task();
    assert_old_shape(
        event(
            v1::ThreadChange {
                change: Some(ThreadChangeCase::Task(Box::new(v1::TaskChange {
                    event: claimed.into(),
                }))),
            },
            Some(task),
        ),
        r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":{"task":{"event":"claimed","lease":{"holder":"ada","epoch":1,"expires_at_ms":5010}}},"message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":{"status":{"state":"claimed","lease":{"holder":"ada","epoch":1,"expires_at_ms":5010}},"attempts":1,"workload_only":false,"assignee":null,"needs":[],"completed_needs":[]},"receipt":null}"#,
    );
}

#[test]
fn collaboration_matches_pre_migration_shape() {
    assert_old_shape(
        event(
            v1::ThreadChange {
                change: Some(ThreadChangeCase::Collaboration(Box::new(v1::CollaborationChange {
                    action: v1::ConversationAction {
                        action: Some(ConversationActionCase::AddReaction(Box::new(
                            v1::ConversationAddReaction {
                                message: "msg-1".into(),
                                content: "+1".into(),
                            },
                        ))),
                    }
                    .into(),
                }))),
            },
            None,
        ),
        r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":{"collaboration":{"add_reaction":{"message":"msg-1","content":"+1"}}},"message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":null,"receipt":null}"#,
    );
}

#[test]
fn lock_matches_pre_migration_shape() {
    assert_old_shape(
        event(
            v1::ThreadChange {
                change: Some(ThreadChangeCase::Collaboration(Box::new(v1::CollaborationChange {
                    action: v1::ConversationAction {
                        action: Some(ConversationActionCase::Lock(Box::new(v1::ConversationLock {
                            reason: Some("ship".into()),
                        }))),
                    }
                    .into(),
                }))),
            },
            None,
        ),
        r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":{"collaboration":{"lock":{"reason":"ship"}}},"message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":null,"receipt":null}"#,
    );
}

#[test]
fn ready_task_event_matches_pre_migration_shape() {
    assert_old_shape(
        event(
            v1::ThreadChange {
                change: Some(ThreadChangeCase::Task(Box::new(v1::TaskChange {
                    event: v1::TaskEvent {
                        event: Some(TaskEventCase::Ready(Box::default())),
                    }
                    .into(),
                }))),
            },
            None,
        ),
        r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":{"task":{"event":"ready"}},"message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":null,"receipt":null}"#,
    );
}

fn assert_feed_change_round_trip(change: ThreadChangeCase) {
    let original = event(v1::ThreadChange { change: Some(change) }, None);
    let encoded = serde_json::to_value(FeedPayload::Thread(Box::new(original.clone()))).unwrap();
    let FeedPayload::Thread(decoded) = serde_json::from_value(encoded).expect("decode watcher payload") else {
        panic!("expected thread payload");
    };
    assert_eq!(decoded.change, original.change);
}

#[test]
fn dependency_feed_change_round_trip() {
    for position_only in [false, true] {
        let dependency = v1::TaskDependencyChangedEvent {
            dependency: "thr-2".into(),
            completed: true,
            observed_position: 42,
            position_only: Some(position_only),
        };
        assert_feed_change_round_trip(ThreadChangeCase::Task(Box::new(v1::TaskChange {
            event: v1::TaskEvent {
                event: Some(dependency.into()),
            }
            .into(),
        })));
    }
}

#[test]
fn closure_feed_change_round_trip() {
    assert_feed_change_round_trip(
        v1::ClaimAttemptClosed {
            request: "request".into(),
            attempt: 7,
        }
        .into(),
    );
    assert_feed_change_round_trip(
        v1::GraphEffectClosed {
            proposal: "proposal".into(),
        }
        .into(),
    );
}
