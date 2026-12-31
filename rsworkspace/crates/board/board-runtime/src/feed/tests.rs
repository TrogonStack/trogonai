use board_domain::{
    board::{BoardAction, BoardCommand, ChannelPattern, Grant, Grantee, Principal, v1 as board_v1},
    issue_relationships::{RelationshipEventCase, v1},
    task::{Task, TaskCommand, TaskExt},
    thread::{Labels, ThreadAction, ThreadCommand},
};
use serde_json::{Value, json};
use trogonai_board_proto::v1::__buffa::oneof::{principal::Kind as PrincipalKind, target::Target as TargetKind};
use trogonai_board_threads_proto::threads::{
    ThreadChangeCase,
    v1::{self as threads_v1, __buffa::oneof::attachment::Source},
};

use super::*;
use crate::test_support::Server;

fn relationship(event: RelationshipEventCase) -> RelationshipEvent {
    RelationshipEvent { event: Some(event) }
}

fn child_placed() -> RelationshipEvent {
    relationship(RelationshipEventCase::ChildPlaced(Box::new(v1::ChildPlaced {
        child_issue_id: "iss_child".into(),
        parent_issue_id: "iss_parent".into(),
        before_issue_id: Some("iss_sibling".into()),
        previous_parent_issue_id: Some("iss_previous".into()),
    })))
}

fn encoded_change(change: RelationshipEvent) -> Value {
    let payload = FeedPayload::IssueRelationship {
        thread: "thr_parent".into(),
        channel: "dev".parse().unwrap(),
        change: change.clone(),
    };
    let mut encoded = serde_json::to_value(&payload).unwrap();
    assert_eq!(encoded["aggregate"], "issue_relationship");
    assert_eq!(encoded["event"]["thread"], "thr_parent");
    let FeedPayload::IssueRelationship { change: decoded, .. } = serde_json::from_value(encoded.clone()).unwrap()
    else {
        panic!("expected a relationship payload");
    };
    assert_eq!(decoded, change);
    encoded["event"]["change"].take()
}

#[test]
fn relationship_events_are_protobuf_json() {
    assert_eq!(
        encoded_change(child_placed()),
        json!({"childPlaced": {
            "childIssueId": "iss_child",
            "parentIssueId": "iss_parent",
            "beforeIssueId": "iss_sibling",
            "previousParentIssueId": "iss_previous",
        }})
    );
}

#[test]
fn relationships_nested_in_a_transfer_decision_are_protobuf_json() {
    let decision = relationship(RelationshipEventCase::TransferDecided(Box::new(
        v1::TransferRelationshipDecision {
            transfer_id: "transfer".into(),
            step: "copy".into(),
            input_digest: b"digest".to_vec(),
            applied: vec![child_placed()],
            quarantined: Vec::new(),
        },
    )));
    assert_eq!(
        encoded_change(decision),
        json!({"transferDecided": {
            "transferId": "transfer",
            "step": "copy",
            "inputDigest": "ZGlnZXN0",
            "applied": [{"childPlaced": {
                "childIssueId": "iss_child",
                "parentIssueId": "iss_parent",
                "beforeIssueId": "iss_sibling",
                "previousParentIssueId": "iss_previous",
            }}],
        }})
    );
}

#[test]
fn issue_references_in_feed_payloads_are_named_after_issues() {
    let artifact = FeedPayload::Artifact {
        issue_id: "iss_1".into(),
        channel: "dev".parse().unwrap(),
        number: 4,
        revision: 1,
        kind: "artifact.created".into(),
    };
    assert_eq!(
        serde_json::to_value(artifact).unwrap(),
        json!({"aggregate": "artifact", "event": {
            "issue_id": "iss_1", "channel": "dev", "number": 4, "revision": 1, "kind": "artifact.created",
        }})
    );
    let duplicate = FeedPayload::DuplicateRelationship {
        thread: "thr_1".into(),
        channel: "dev".parse().unwrap(),
        source_issue_id: "iss_2".into(),
        canonical_issue_id: "iss_1".into(),
        kind: "issue.duplicate_marked".into(),
    };
    assert_eq!(
        serde_json::to_value(duplicate).unwrap(),
        json!({"aggregate": "duplicate_relationship", "event": {
            "thread": "thr_1", "channel": "dev", "source_issue_id": "iss_2", "canonical_issue_id": "iss_1",
            "kind": "issue.duplicate_marked",
        }})
    );
}

/// Encodes a payload, checks that decoding restores it, and returns the event as JSON.
fn encoded_event(payload: &FeedPayload, aggregate: &str) -> Value {
    let mut encoded = serde_json::to_value(payload).unwrap();
    assert_eq!(encoded["aggregate"], aggregate);
    let decoded: FeedPayload = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), encoded);
    encoded["event"].take()
}

fn thread_event(change: ThreadChangeCase, task: Option<Task>) -> ThreadEvent {
    ThreadEvent {
        thread_id: "thr_1".into(),
        channel: "dev".into(),
        actor: "ada".into(),
        change: threads_v1::ThreadChange { change: Some(change) }.into(),
        message: threads_v1::Message {
            id: "msg_1".into(),
            author: "ada".into(),
            revision: 1,
            content: threads_v1::Content {
                markdown: "hello".into(),
                ..Default::default()
            }
            .into(),
            labels: Labels::from([("project".into(), "board".into())]).into(),
            mentions: threads_v1::StringSet {
                values: vec!["grace".into()],
            }
            .into(),
            mentioned_actors: threads_v1::MentionedActors::default().into(),
            ..Default::default()
        }
        .into(),
        root_labels: Labels::from([("root".into(), "yes".into())]).into(),
        task: task.into(),
        ..Default::default()
    }
}

#[test]
fn board_events_are_protobuf_json() {
    let registered = board_v1::WatcherRegistered {
        watcher: board_v1::Watcher {
            id: "builds".into(),
            filter: board_v1::EventFilter {
                kinds: vec!["message.posted".into()],
                ..Default::default()
            }
            .into(),
            target: board_v1::Target {
                target: Some(TargetKind::Nats("board.watchers.targets.builds".into())),
            }
            .into(),
            owner: board_v1::Owner {
                principal: board_v1::Principal {
                    kind: Some(PrincipalKind::Person(Box::new(board_v1::PrincipalId {
                        value: "ada".into(),
                    }))),
                }
                .into(),
                ..Default::default()
            }
            .into(),
        }
        .into(),
    };
    assert_eq!(
        encoded_event(
            &FeedPayload::Board(BoardEvent {
                event: Some(registered.into()),
            }),
            "board"
        ),
        json!({"watcherRegistered": {"watcher": {
            "id": "builds",
            "filter": {"kinds": ["message.posted"], "includeBookkeeping": false},
            "target": {"nats": "board.watchers.targets.builds"},
            "owner": {"principal": {"person": {"value": "ada"}}},
        }}})
    );
}

#[test]
fn thread_events_are_protobuf_json() {
    let mut task = Task::create(BTreeSet::new());
    let claimed = task
        .decide(&TaskCommand::Claim { lease_ms: 5000 }, "ada", 10)
        .unwrap()
        .remove(0);
    task.apply(&claimed);
    let change = ThreadChangeCase::Task(Box::new(threads_v1::TaskChange { event: claimed.into() }));
    let lease = json!({"holder": "ada", "epoch": "1", "expiresAtMs": "5010"});
    assert_eq!(
        encoded_event(
            &FeedPayload::Thread(Box::new(thread_event(change, Some(task)).into())),
            "thread"
        ),
        json!({
            "threadId": "thr_1",
            "channel": "dev",
            "actor": "ada",
            "change": {"task": {"event": {"claimed": {"lease": lease}}}},
            "message": {
                "id": "msg_1",
                "author": "ada",
                "revision": "1",
                "content": {"markdown": "hello"},
                "labels": {"entries": [{"key": "project", "value": "board"}]},
                "mentions": {"values": ["grace"]},
                "mentionedActors": {},
            },
            "rootLabels": {"entries": [{"key": "root", "value": "yes"}]},
            "task": {
                "status": {"claimed": {"lease": lease}},
                "attempts": "1",
                "workloadOnly": false,
                "needs": {},
                "completedNeeds": {},
            },
        })
    );
}

const BOARD: &str = "brd_01jd0000000000000000000000";
const THREAD: &str = "thr_01jd0000000000000000000001";

/// Posts a message with a provider attachment and returns the caller who may read it.
async fn post_with_attachment(store: &Store) -> AccessContext {
    for action in [
        BoardAction::Create {
            name: "Engineering".into(),
        },
        BoardAction::CreateChannel {
            path: "dev".parse().unwrap(),
        },
        BoardAction::Grant(Grant {
            id: "reader".into(),
            pattern: ChannelPattern::Everywhere,
            grantee: Grantee::Everyone,
            permissions: [Permission::Read].into(),
        }),
    ] {
        let board_id = BOARD.into();
        store.board(&BoardCommand { board_id, action }).await.unwrap();
    }
    let content = threads_v1::Content {
        markdown: "quarterly report".into(),
        attachments: vec![threads_v1::Attachment {
            id: "att_00000000-0000-4000-8000-000000000001".into(),
            name: "report.txt".into(),
            content_type: "text/plain".into(),
            size: 12,
            source: Some(Source::Provider(Box::default())),
            uploader: board_v1::Principal::default().into(),
            availability: Some(threads_v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let command = ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: THREAD.into(),
        actor: "ada".into(),
        idempotency_key: None,
        action: ThreadAction::Post {
            channel: "dev".into(),
            content,
            labels: Labels::default(),
        },
    };
    store.append_thread(BOARD, &command, None).await.unwrap();
    AccessContext {
        github: None,
        principal: Principal::Person("ada".to_owned().try_into().unwrap()),
        groups: Default::default(),
        role_cap: [Permission::Read].into(),
        delegated_cap: None,
    }
}

#[tokio::test]
async fn a_recent_page_with_a_message_filter_stays_redacted() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let caller = post_with_attachment(&store).await;
    let message_filter = RecentMessageFilter::new(Some("quarterly"), Vec::new());
    let events = Feed::new(&store)
        .read_recent_scoped(
            BOARD,
            &caller,
            &EventFilter {
                thread: Some(THREAD.into()),
                ..Default::default()
            },
            RecentFeedPage {
                limit: 10,
                message_filter: Some(&message_filter),
            },
            async || Ok(caller.clone()),
            None::<&OneBoard<'_>>,
        )
        .await
        .unwrap();
    let [event] = events.as_slice() else {
        panic!("expected one matching event, got {}", events.len());
    };
    let payload = serde_json::to_value(&event.event).unwrap();
    assert_eq!(
        payload["event"]["message"]["content"]["attachments"],
        json!([{
            "id": "att_00000000-0000-4000-8000-000000000001",
            "name": "report.txt",
            "contentType": "text/plain",
            "size": "12",
            "availability": "ATTACHMENT_AVAILABILITY_PENDING",
        }])
    );
}
