#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::{
    board::{AccessContext, BoardAction, ChannelPattern, Grant, Grantee, Permission, Principal},
    issue::{Issue, IssueChange, IssueStatus, NewIssue},
    issue_relationships::RelationshipAction as Action,
};
use board_runtime::{
    Store,
    access::Caller,
    feed::{EventFilter, Feed, FeedPayload},
};

const BOARD: &str = "brd_01jd0000000000000000000010";

fn caller(id: &str) -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person(id.to_owned().try_into().unwrap()),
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

async fn setup() -> (common::Server, Store, Caller) {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let author = caller("author");
    store
        .mutate_board(BOARD, &author, BoardAction::Create { name: "Issues".into() })
        .await
        .unwrap();
    (server, store, author)
}

async fn issue(store: &Store, author: &Caller, channel: &str, title: &str) -> Issue {
    store
        .create_issue(
            BOARD,
            author,
            NewIssue {
                tenant: Default::default(),
                title: title.into(),
                channel: channel.parse().unwrap(),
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

#[tokio::test]
async fn ordered_hierarchy_dependency_and_duplicate_views_respect_visibility_after_restart() {
    let (server, store, author) = setup().await;
    let parent = issue(&store, &author, "public", "parent").await;
    let open = issue(&store, &author, "public", "open").await;
    let closed = issue(&store, &author, "public", "closed").await;
    let private = issue(&store, &author, "private", "hidden").await;
    let reader = caller("reader");
    for (id, grantee, pattern, permissions) in [
        (
            "reader",
            reader.access.principal.clone(),
            ChannelPattern::Everywhere,
            [Permission::Read].into(),
        ),
        (
            "private",
            author.access.principal.clone(),
            "private".to_owned().try_into().unwrap(),
            author.access.role_cap.clone(),
        ),
    ] {
        store
            .mutate_board(
                BOARD,
                &author,
                BoardAction::Grant(Grant {
                    id: id.into(),
                    grantee: Grantee::Individual(grantee),
                    pattern,
                    permissions,
                }),
            )
            .await
            .unwrap();
    }
    for child in [&open, &closed, &private] {
        store
            .mutate_issue_relationship(
                BOARD,
                &author,
                &child.id,
                Action::SetParent {
                    parent: parent.number.to_string(),
                    before: None,
                },
            )
            .await
            .unwrap();
    }
    store
        .mutate_issue_relationship(
            BOARD,
            &author,
            &parent.id,
            Action::ReorderChild {
                child: closed.id.clone(),
                before: Some(open.id.clone()),
            },
        )
        .await
        .unwrap();
    store
        .update_issue(
            BOARD,
            &author,
            &closed.id,
            None,
            vec![IssueChange::Status(IssueStatus::Done)],
            None,
        )
        .await
        .unwrap();
    store
        .mutate_issue_relationship(
            BOARD,
            &author,
            &private.id,
            Action::AddBlocks {
                blocked: open.id.clone(),
            },
        )
        .await
        .unwrap();
    store
        .mutate_issue_relationship(
            BOARD,
            &author,
            &private.id,
            Action::MarkDuplicate {
                canonical: parent.id.clone(),
            },
        )
        .await
        .unwrap();
    store
        .mutate_issue_relationship(
            BOARD,
            &author,
            &open.id,
            Action::MarkDuplicate {
                canonical: private.id.clone(),
            },
        )
        .await
        .unwrap();

    store
        .mutate_issue_relationship(
            BOARD,
            &author,
            &private.id,
            Action::AddRelated {
                issue_id: parent.id.clone(),
            },
        )
        .await
        .unwrap();
    assert!(
        store
            .mutate_issue_relationship(
                BOARD,
                &author,
                &parent.id,
                Action::AddRelated {
                    issue_id: private.id.clone()
                }
            )
            .await
            .is_err()
    );
    let store = Store::open(server.jetstream().await).await.unwrap();
    let full = store.issue_relationships(BOARD, &author, &parent.id).await.unwrap();
    assert_eq!(full.children, [closed.id.clone(), open.id.clone(), private.id.clone()]);
    assert_eq!(full.duplicates.as_slice(), std::slice::from_ref(&private.id));
    assert_eq!(full.related.as_slice(), std::slice::from_ref(&private.id));
    assert_eq!(
        (
            full.progress.total,
            full.progress.completed,
            full.progress.percent_completed
        ),
        (3, 3, 100)
    );
    let public = store.issue_relationships(BOARD, &reader, &parent.id).await.unwrap();
    assert_eq!(public.children, [closed.id.clone(), open.id.clone()]);
    assert!(public.duplicates.is_empty());
    assert!(public.related.is_empty());
    let other_side = store.issue_relationships(BOARD, &author, &private.id).await.unwrap();
    assert_eq!(other_side.related.as_slice(), std::slice::from_ref(&parent.id));
    store
        .mutate_issue_relationship(
            BOARD,
            &author,
            &parent.id,
            Action::RemoveRelated {
                issue_id: private.id.clone(),
            },
        )
        .await
        .unwrap();
    assert!(
        store
            .issue_relationships(BOARD, &author, &private.id)
            .await
            .unwrap()
            .related
            .is_empty()
    );
    assert_eq!((public.progress.total, public.progress.completed), (2, 2));
    let visible = store.issue_relationships(BOARD, &reader, &open.id).await.unwrap();
    assert_eq!(visible.parent.as_ref(), Some(&parent.id));
    assert!(visible.blocked_by.is_empty() && visible.duplicate_of.is_none());
    assert!(
        store
            .mutate_issue_relationship(BOARD, &reader, &open.id, Action::RemoveParent)
            .await
            .is_err()
    );
    let reopened = store
        .mutate_issue_relationship(BOARD, &author, &open.id, Action::UnmarkDuplicate)
        .await
        .unwrap();
    assert!(reopened.duplicate_of.is_none());
    assert_eq!(reopened.blocked_by.as_slice(), std::slice::from_ref(&private.id));
    let summary = store.issue_relationships(BOARD, &reader, &parent.id).await.unwrap();
    assert_eq!(
        (summary.progress.completed, summary.progress.percent_completed),
        (1, 50)
    );
    let filter = EventFilter {
        thread: Some(parent.thread_id.clone()),
        kinds: ["issue.child_placed".into()].into(),
        ..Default::default()
    };
    let feed = Feed::new(&store)
        .read(BOARD, &reader.access, None, &filter, 50)
        .await
        .unwrap();
    assert_eq!(feed.len(), 3);
    for record in feed {
        let payload = serde_json::to_value(&record.event).unwrap();
        assert!(payload.pointer("/event/change/childPlaced/parentIssueId").is_some());
        let FeedPayload::IssueRelationship { change, .. } = record.event else {
            panic!("expected relationship event")
        };
        assert!(!change.affected().contains(&private.id.as_str()));
    }
    store
        .mutate_issue_relationship(
            BOARD,
            &author,
            &open.id,
            Action::RemoveBlockedBy {
                blocker: private.id.clone(),
            },
        )
        .await
        .unwrap();
    assert!(
        store
            .issue_relationships(BOARD, &author, &private.id)
            .await
            .unwrap()
            .blocks
            .is_empty()
    );
    store
        .mutate_issue_relationship(BOARD, &author, &closed.id, Action::RemoveParent)
        .await
        .unwrap();
    assert!(
        store
            .issue_relationships(BOARD, &reader, &closed.id)
            .await
            .unwrap()
            .parent
            .is_none()
    );
}

#[tokio::test]
async fn racing_inverse_links_cannot_form_cycles_and_rejected_reparent_is_atomic() {
    let (server, store, author) = setup().await;
    let a = issue(&store, &author, "dev", "a").await.id;
    let b = issue(&store, &author, "dev", "b").await.id;
    let other = Store::open(server.jetstream().await).await.unwrap();
    for (left, right) in [
        (
            Action::SetParent {
                parent: b.clone(),
                before: None,
            },
            Action::SetParent {
                parent: a.clone(),
                before: None,
            },
        ),
        (
            Action::AddBlockedBy { blocker: b.clone() },
            Action::AddBlockedBy { blocker: a.clone() },
        ),
        (
            Action::MarkDuplicate { canonical: b.clone() },
            Action::MarkDuplicate { canonical: a.clone() },
        ),
    ] {
        let (one, two) = tokio::join!(
            store.mutate_issue_relationship(BOARD, &author, &a, left),
            other.mutate_issue_relationship(BOARD, &author, &b, right)
        );
        assert_ne!(
            one.is_ok(),
            two.is_ok(),
            "expected one accepted inverse edge: {one:?}, {two:?}"
        );
    }
    let one = store.issue_relationships(BOARD, &author, &a).await.unwrap();
    let two = store.issue_relationships(BOARD, &author, &b).await.unwrap();
    assert_ne!(one.parent.is_some(), two.parent.is_some());
    assert_eq!(one.blocked_by, two.blocks.iter().map(|_| b.clone()).collect::<Vec<_>>());
    assert_ne!(one.duplicate_of.is_some(), two.duplicate_of.is_some());
    let (parent, child) = if one.parent.is_some() { (&b, &a) } else { (&a, &b) };
    let fresh = issue(&store, &author, "dev", "fresh").await.id;
    assert!(
        store
            .mutate_issue_relationship(
                BOARD,
                &author,
                child,
                Action::SetParent {
                    parent: fresh,
                    before: Some(parent.clone())
                }
            )
            .await
            .is_err()
    );
    assert_eq!(
        store
            .issue_relationships(BOARD, &author, child)
            .await
            .unwrap()
            .parent
            .as_ref(),
        Some(parent)
    );
}
