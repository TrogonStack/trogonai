#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    issue::{Issue, IssueStatus, NewIssue},
    issue_relationships::{RelationshipAction, RelationshipCommand, RelationshipEvent, RelationshipEventCase, v1},
};
use trogon_decider_runtime::{CommandError, Headers, StreamPosition};

use super::feed::FeedError;
use super::{cached_graph, state_v1};
use crate::{Store, access::Caller, relationship_scope::IssueRef, test_support::Server};

const BOARD: &str = "brd-01jd0000000000000000000010";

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

async fn issue(store: &Store, caller: &Caller, title: &str) -> Issue {
    store
        .create_issue(
            BOARD,
            caller,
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
            },
            Some(title),
        )
        .await
        .unwrap()
}

fn blocks(blocked: &str, blocker: &str) -> RelationshipCommand {
    let qualify = |id: &str| IssueRef { board: BOARD, id }.qualified();
    RelationshipCommand {
        event: RelationshipEvent {
            event: Some(RelationshipEventCase::DependencyAdded(Box::new(v1::DependencyAdded {
                blocked: qualify(blocked),
                blocker: qualify(blocker),
            }))),
        },
    }
}

async fn cursor(store: &Store) -> u64 {
    let head = store.stream.get_info().await.unwrap().state.last_sequence;
    store.tenant_graph_at(head).await.unwrap().0
}

#[tokio::test]
async fn relationship_write_conflicts_only_with_another_relationship_write() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let caller = author();
    store
        .mutate_board(BOARD, &caller, BoardAction::Create { name: "Issues".into() })
        .await
        .unwrap();
    let a = issue(&store, &caller, "a").await.id;
    let b = issue(&store, &caller, "b").await.id;
    let c = issue(&store, &caller, "c").await.id;
    store
        .mutate_issue_relationship(
            BOARD,
            &caller,
            &a,
            RelationshipAction::AddBlockedBy { blocker: b.clone() },
        )
        .await
        .unwrap();
    let observed = StreamPosition::try_new(cursor(&store).await).unwrap();
    let feed = store.relationship_feed(BOARD);
    let headers = || Headers::from_entries([("actor", caller.actor())]).unwrap();

    issue(&store, &caller, "unrelated").await;
    feed.command(&blocks(&c, &a))
        .with_headers(headers())
        .with_expected_revision(observed)
        .execute()
        .await
        .expect("a write on another subject of the stream must not conflict");

    let moved = feed
        .command(&blocks(&c, &b))
        .with_headers(headers())
        .with_expected_revision(observed)
        .execute()
        .await;
    assert!(
        matches!(moved, Err(CommandError::Append(FeedError::Conflict))),
        "{moved:?}"
    );
}

#[test]
fn legacy_graph_projection_respects_its_cursor_and_restores_both_endpoints() {
    let old = br#"{"cursor":2,"state":{"related":[{"issue":"board/a","other":"board/b"}]}}"#;
    assert!(cached_graph(old, 1).is_none());
    let (cursor, graph) = cached_graph(old, 2).unwrap();
    assert_eq!(cursor, 2);
    assert_eq!(
        graph.related,
        [state_v1::RelatedEntry {
            issue: "board/a".into(),
            other: "board/b".into()
        }]
    );
}
