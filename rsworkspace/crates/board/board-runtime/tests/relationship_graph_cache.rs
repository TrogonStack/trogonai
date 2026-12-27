#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use anyhow::Result;
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    issue::{Issue, IssueStatus, NewIssue},
    issue_relationships::{RelationshipAction as Action, RelationshipEvent, RelationshipEventCase, v1},
};
use board_runtime::{Store, access::Caller, issue_relationships::BoardCallers};
use trogon_decider::{EventEncode, EventType};
use trogon_decider_runtime::{
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
    snapshot::{EncodedSnapshot, decode_snapshot},
};
use trogon_std::{NowV7, UuidV7Generator};
use trogonai_proto::board::relationships::state_v1;

const FIRST: &str = "brd_01jd0000000000000000000040";
const SECOND: &str = "brd_01jd0000000000000000000041";
const SNAPSHOT: &str = "tenant.issue_relationships.v1";

struct Credentials {
    who: Caller,
    only: Option<&'static str>,
}

impl BoardCallers for Credentials {
    async fn caller(&self, board: &str) -> Result<Option<Caller>> {
        Ok(self.only.is_none_or(|scope| scope == board).then(|| self.who.clone()))
    }
}

fn caller() -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("owner".to_owned().try_into().unwrap()),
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

async fn create(store: &Store, board: &str, caller: &Caller, title: &str) -> Result<Issue> {
    store
        .create_issue(
            board,
            caller,
            NewIssue {
                tenant: Default::default(),
                title: title.into(),
                body: String::new(),
                channel: "dev".parse().unwrap(),
                status: IssueStatus::Todo,
                fields: Default::default(),
                labels: Default::default(),
                assignees: Default::default(),
                milestone: None,
                issue_type: None,
            },
            None,
        )
        .await
}

fn related(issue: &str, other: &str) -> RelationshipEvent {
    RelationshipEvent {
        event: Some(RelationshipEventCase::RelatedAdded(Box::new(v1::RelatedAdded {
            issue_id: issue.into(),
            other_issue_id: other.into(),
        }))),
    }
}

fn unrelated(issue: &str, other: &str) -> RelationshipEvent {
    RelationshipEvent {
        event: Some(RelationshipEventCase::RelatedRemoved(Box::new(v1::RelatedRemoved {
            issue_id: issue.into(),
            other_issue_id: other.into(),
        }))),
    }
}

async fn publish(js: &async_nats::jetstream::Context, board: &str, event: &RelationshipEvent) -> Result<u64> {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Trogon-Event-Type", event.event_type()?);
    headers.insert("Nats-Msg-Id", NowV7::now_v7(&UuidV7Generator).to_string());
    let ack = js
        .publish_with_headers(
            format!("trogonai.board.v1.events.{board}.issue_relationships.relationships"),
            headers,
            event.encode()?.into(),
        )
        .await?
        .await?;
    Ok(ack.sequence)
}

struct Fixture {
    server: common::Server,
    store: Store,
    caller: Caller,
    first: Issue,
    second: Issue,
    last_relationship: u64,
}

async fn fixture() -> Result<Fixture> {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let caller = caller();
    let all = Credentials {
        who: caller.clone(),
        only: None,
    };
    for board in [FIRST, SECOND] {
        store
            .mutate_board(board, &caller, BoardAction::Create { name: board.into() })
            .await?;
    }
    let first = create(&store, FIRST, &caller, "first").await?;
    let second = create(&store, SECOND, &caller, "second").await?;
    for n in 0..33 {
        let event = if n % 2 == 0 {
            related(&first.id, &second.id)
        } else {
            unrelated(&first.id, &second.id)
        };
        publish(&js, FIRST, &event).await?;
    }
    store
        .change_scoped_relationship(
            FIRST,
            &all,
            &first.id,
            Action::AddRelated {
                issue_id: format!("{SECOND}/{}", second.id),
            },
        )
        .await?;
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let last_relationship = stream
        .get_last_raw_message_by_subject(&format!(
            "trogonai.board.v1.events.{FIRST}.issue_relationships.relationships"
        ))
        .await?
        .sequence;
    Ok(Fixture {
        server,
        store,
        caller,
        first,
        second,
        last_relationship,
    })
}

fn qualified(board: &str, id: &str) -> String {
    format!("{board}/{id}")
}

fn assert_cross_board_relation(snapshot: &state_v1::IssueGraphSnapshot, first: &Issue, second: &Issue) {
    let first = qualified(FIRST, &first.id);
    let second = qualified(SECOND, &second.id);
    assert!(snapshot.related.iter().any(|entry| {
        (entry.issue_id == first && entry.other_issue_id == second)
            || (entry.issue_id == second && entry.other_issue_id == first)
    }));
}

#[tokio::test]
async fn tenant_graph_cache_round_trips_protobuf_snapshots_and_rebuilds() -> Result<()> {
    let Fixture {
        server,
        store,
        caller,
        first,
        second,
        last_relationship,
    } = fixture().await?;
    let all = Credentials {
        who: caller.clone(),
        only: None,
    };
    let bucket = server.jetstream().await.get_key_value("board-snapshots").await?;
    let _ = bucket.delete(SNAPSHOT).await;

    let cold = store.scoped_relationships(FIRST, &all, &first.id).await?;
    let remote = qualified(SECOND, &second.id);
    assert!(cold.related.contains(&remote));
    let data = bucket.get(SNAPSHOT).await?.expect("cold replay writes a snapshot");
    let encoded = EncodedSnapshot::from_bytes(&data)?;
    assert_eq!(
        encoded.r#type,
        "trogonai.board.relationships.state.v1.IssueGraphSnapshot"
    );
    let snapshot = decode_snapshot::<state_v1::IssueGraphSnapshot>(encoded)?;
    assert_eq!(snapshot.position.as_u64(), last_relationship);
    assert_cross_board_relation(&snapshot.payload, &first, &second);

    let warm = store.scoped_relationships(FIRST, &all, &first.id).await?;
    assert_eq!(warm.related, cold.related);

    bucket.put(SNAPSHOT, b"not a snapshot".to_vec().into()).await?;
    let rebuilt = store.scoped_relationships(FIRST, &all, &first.id).await?;
    assert_eq!(rebuilt.related, cold.related);
    let data = bucket.get(SNAPSHOT).await?.expect("invalid snapshot is replaced");
    let encoded = EncodedSnapshot::from_bytes(&data)?;
    assert_eq!(
        encoded.r#type,
        "trogonai.board.relationships.state.v1.IssueGraphSnapshot"
    );

    bucket.delete(SNAPSHOT).await?;
    let rebuilt = store.scoped_relationships(FIRST, &all, &first.id).await?;
    assert_eq!(rebuilt.related, cold.related);
    assert!(bucket.get(SNAPSHOT).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn tenant_graph_cache_replays_when_parent_and_child_indexes_disagree() -> Result<()> {
    let fixture = fixture().await?;
    let callers = Credentials {
        who: fixture.caller.clone(),
        only: None,
    };
    let bucket = fixture
        .server
        .jetstream()
        .await
        .get_key_value("board-snapshots")
        .await?;
    let expected = fixture
        .store
        .scoped_relationships(FIRST, &callers, &fixture.first.id)
        .await?;
    let inconsistent = state_v1::IssueGraphSnapshot {
        parents: vec![state_v1::ParentEntry {
            child_issue_id: qualified(FIRST, &fixture.first.id),
            parent_issue_id: qualified(SECOND, &fixture.second.id),
        }],
        ..Default::default()
    };
    let snapshot = EncodedSnapshot::new(
        state_v1::IssueGraphSnapshot::snapshot_type()?.as_str(),
        StreamPosition::try_new(fixture.last_relationship)?,
        SnapshotPayloadEncode::encode(&inconsistent)?,
    );
    bucket.put(SNAPSHOT, snapshot.into_bytes()?.into()).await?;

    let restored = fixture
        .store
        .scoped_relationships(FIRST, &callers, &fixture.first.id)
        .await?;
    assert_eq!(restored, expected);
    Ok(())
}

#[tokio::test]
async fn tenant_graph_cache_replays_when_snapshot_is_ahead_of_head() -> Result<()> {
    let Fixture {
        server,
        store,
        caller,
        first,
        second,
        last_relationship,
    } = fixture().await?;
    let all = Credentials {
        who: caller.clone(),
        only: None,
    };
    let js = server.jetstream().await;
    let bucket = js.get_key_value("board-snapshots").await?;
    let head = js
        .get_stream("BOARD_EVENTS")
        .await?
        .get_info()
        .await?
        .state
        .last_sequence;
    let snapshot_type = state_v1::IssueGraphSnapshot::snapshot_type()?;
    let payload = SnapshotPayloadEncode::encode(&state_v1::IssueGraphSnapshot::default())?;
    let ahead =
        EncodedSnapshot::new(snapshot_type.as_str(), StreamPosition::try_new(head + 100)?, payload).into_bytes()?;
    bucket.put(SNAPSHOT, ahead.into()).await?;

    let view = store.scoped_relationships(FIRST, &all, &first.id).await?;
    let remote = qualified(SECOND, &second.id);
    assert!(view.related.contains(&remote));
    let data = bucket.get(SNAPSHOT).await?.expect("ahead snapshot is replaced");
    let snapshot = decode_snapshot::<state_v1::IssueGraphSnapshot>(EncodedSnapshot::from_bytes(&data)?)?;
    assert_eq!(snapshot.position.as_u64(), last_relationship);
    assert_cross_board_relation(&snapshot.payload, &first, &second);
    Ok(())
}
