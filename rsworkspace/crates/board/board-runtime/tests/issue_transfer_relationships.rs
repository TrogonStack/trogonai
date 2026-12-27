#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use anyhow::Result;
use async_nats::jetstream;
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    issue::{IssueStatus, NewIssue},
    issue_relationships::{IssueGraph, RelationshipAction, RelationshipEvent, RelationshipEventCase},
};
use board_runtime::{Store, access::Caller, issue_relationships::BoardCallers};
use trogon_decider::{EventData, EventDecode, Evolve};

#[cfg(feature = "test-support")]
use board_runtime::issues::transfers::test_hook::{CrashAfter, INTERRUPT};
#[cfg(feature = "test-support")]
use trogon_decider::{EventEncode, EventType};
const A: &str = "brd_01jd0000000000000000000050";
const B: &str = "brd_01jd0000000000000000000051";
const C: &str = "brd_01jd0000000000000000000052";

struct Credentials(Caller, Option<&'static str>);
impl BoardCallers for Credentials {
    async fn caller(&self, board: &str) -> Result<Option<Caller>> {
        Ok(self.1.is_none_or(|only| board == only).then(|| self.0.clone()))
    }
}

fn owner() -> Caller {
    Caller {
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
    }
}

fn data(title: &str) -> NewIssue {
    NewIssue {
        title: title.into(),
        channel: "dev".parse().unwrap(),
        body: String::new(),
        status: IssueStatus::Todo,
        labels: Default::default(),
        assignees: Default::default(),
        fields: Default::default(),
        issue_type: None,
        milestone: None,
        tenant: Default::default(),
    }
}

async fn boards(store: &Store, who: &Caller) -> Result<()> {
    for board in [A, B] {
        store
            .for_board(board)
            .await?
            .mutate_board(board, who, BoardAction::Create { name: board.into() })
            .await?;
    }
    Ok(())
}

fn qualify(board: &str, id: &mut String) {
    if !id.contains('/') {
        *id = format!("{board}/{id}");
    }
}

fn qualify_event(board: &str, event: &mut RelationshipEvent) {
    let Some(event) = event.event.as_mut() else {
        return;
    };
    match event {
        RelationshipEventCase::TransferDecided(receipt) => {
            for applied in &mut receipt.applied {
                qualify_event(board, applied);
            }
        }
        RelationshipEventCase::Relocated(event) => {
            qualify(board, &mut event.previous_issue_id);
            qualify(board, &mut event.current_issue_id);
        }
        RelationshipEventCase::RelatedAdded(event) => {
            qualify(board, &mut event.issue_id);
            qualify(board, &mut event.other_issue_id);
        }
        RelationshipEventCase::RelatedRemoved(event) => {
            qualify(board, &mut event.issue_id);
            qualify(board, &mut event.other_issue_id);
        }
        RelationshipEventCase::ChildPlaced(event) => {
            qualify(board, &mut event.child_issue_id);
            qualify(board, &mut event.parent_issue_id);
            for id in event
                .before_issue_id
                .iter_mut()
                .chain(event.previous_parent_issue_id.iter_mut())
            {
                qualify(board, id);
            }
        }
        RelationshipEventCase::ChildRemoved(event) => {
            qualify(board, &mut event.child_issue_id);
            qualify(board, &mut event.parent_issue_id);
        }
        RelationshipEventCase::DependencyAdded(event) => {
            qualify(board, &mut event.blocked_issue_id);
            qualify(board, &mut event.blocker_issue_id);
        }
        RelationshipEventCase::DependencyRemoved(event) => {
            qualify(board, &mut event.blocked_issue_id);
            qualify(board, &mut event.blocker_issue_id);
        }
    }
}

async fn relationship_events(js: &jetstream::Context, board: &str) -> Result<Vec<RelationshipEvent>> {
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let subject = format!("trogonai.board.v1.events.{board}.issue_relationships.relationships");
    let mut events = Vec::new();
    let mut sequence = 1;
    loop {
        let message = match stream.get_first_raw_message_by_subject(&subject, sequence).await {
            Ok(message) => message,
            Err(error) if error.kind() == jetstream::stream::RawMessageErrorKind::NoMessageFound => {
                break;
            }
            Err(error) => return Err(error.into()),
        };
        let kind = message
            .headers
            .get(trogon_decider_nats::TROGON_EVENT_TYPE)
            .map(|value| value.as_str())
            .unwrap_or_default();
        if let Some(mut event) = RelationshipEvent::decode(EventData::new(kind, &message.payload))?.into_decoded() {
            qualify_event(board, &mut event);
            events.push(event);
        }
        sequence = message.sequence + 1;
    }
    Ok(events)
}

async fn relationship_graph(js: &jetstream::Context, board: &str) -> Result<IssueGraph> {
    let mut graph = IssueGraph::default();
    for event in relationship_events(js, board).await? {
        graph = graph.evolve(&event)?;
    }
    Ok(graph)
}

#[tokio::test]
async fn a_moved_parent_keeps_child_order_dependencies_and_related_links() -> Result<()> {
    let (broker_a, broker_b) = tokio::join!(common::Server::start(), common::Server::start());
    let a_js = broker_a.jetstream().await;
    let b_js = broker_b.jetstream().await;
    let source = Store::open(a_js.clone())
        .await?
        .with_board_routes([(B.to_owned(), b_js.clone())])?;
    let destination = Store::open(b_js.clone())
        .await?
        .with_board_routes([(A.to_owned(), a_js)])?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    Box::pin(boards(&source, &who)).await?;
    let parent = Box::pin(source.create_issue(A, &who, data("Parent"), None)).await?;
    let first = Box::pin(source.create_issue(A, &who, data("First"), None)).await?;
    let second = Box::pin(source.create_issue(A, &who, data("Second"), None)).await?;
    let third = Box::pin(source.create_issue(A, &who, data("Third"), None)).await?;
    let blocker = Box::pin(source.create_issue(A, &who, data("Blocker"), None)).await?;
    let blocked = Box::pin(source.create_issue(A, &who, data("Blocked"), None)).await?;
    let peer = Box::pin(source.create_issue(A, &who, data("Peer"), None)).await?;
    for child in [&first, &second, &third] {
        source
            .change_scoped_relationship(
                A,
                &all,
                &child.id,
                RelationshipAction::SetParent {
                    parent: parent.id.clone(),
                    before: None,
                },
            )
            .await?;
    }
    source
        .change_scoped_relationship(
            A,
            &all,
            &parent.id,
            RelationshipAction::ReorderChild {
                child: third.id.clone(),
                before: Some(first.id.clone()),
            },
        )
        .await?;
    source
        .change_scoped_relationship(
            A,
            &all,
            &parent.id,
            RelationshipAction::AddBlockedBy {
                blocker: blocker.id.clone(),
            },
        )
        .await?;
    source
        .change_scoped_relationship(
            A,
            &all,
            &parent.id,
            RelationshipAction::AddBlocks {
                blocked: blocked.id.clone(),
            },
        )
        .await?;
    source
        .change_scoped_relationship(
            A,
            &all,
            &parent.id,
            RelationshipAction::AddRelated {
                issue_id: peer.id.clone(),
            },
        )
        .await?;

    source.transfer_issue(A, &all, &parent.id, B, None, "move").await?;

    let moved = destination.scoped_relationships(B, &all, &parent.id).await?;
    assert_eq!(
        moved.children,
        [
            format!("{A}/{}", third.id),
            format!("{A}/{}", first.id),
            format!("{A}/{}", second.id),
        ]
    );
    assert_eq!(moved.blocked_by, [format!("{A}/{}", blocker.id)]);
    assert_eq!(moved.blocks, [format!("{A}/{}", blocked.id)]);
    assert_eq!(moved.related, [format!("{A}/{}", peer.id)]);
    for child in [&first, &second, &third] {
        let relationship = source.scoped_relationships(A, &all, &child.id).await?;
        assert_eq!(relationship.parent, Some(format!("{B}/{}", parent.id)));
    }

    source.transfer_issue(B, &all, &parent.id, A, None, "back").await?;
    let returned = source.scoped_relationships(A, &all, &parent.id).await?;
    assert_eq!(
        returned.children,
        [third.id.clone(), first.id.clone(), second.id.clone()]
    );
    assert_eq!(returned.blocked_by, [blocker.id]);
    assert_eq!(returned.blocks, [blocked.id]);
    assert_eq!(returned.related, [peer.id]);
    Ok(())
}

#[tokio::test]
async fn siblings_keep_source_order_when_they_move_one_at_a_time() -> Result<()> {
    let (broker_a, broker_b) = tokio::join!(common::Server::start(), common::Server::start());
    let a_js = broker_a.jetstream().await;
    let b_js = broker_b.jetstream().await;
    let source = Store::open(a_js.clone())
        .await?
        .with_board_routes([(B.to_owned(), b_js.clone())])?;
    let destination = Store::open(b_js.clone())
        .await?
        .with_board_routes([(A.to_owned(), a_js)])?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    boards(&source, &who).await?;
    let parent = source.create_issue(A, &who, data("Parent"), None).await?;
    let first = source.create_issue(A, &who, data("First"), None).await?;
    let second = source.create_issue(A, &who, data("Second"), None).await?;
    let third = source.create_issue(A, &who, data("Third"), None).await?;
    for child in [&first, &second, &third] {
        source
            .change_scoped_relationship(
                A,
                &all,
                &child.id,
                RelationshipAction::SetParent {
                    parent: parent.id.clone(),
                    before: None,
                },
            )
            .await?;
    }

    for child in [&second, &first, &third] {
        source
            .transfer_issue(A, &all, &child.id, B, None, child.id.as_str())
            .await?;
    }

    let expected = [
        format!("{B}/{}", first.id),
        format!("{B}/{}", second.id),
        format!("{B}/{}", third.id),
    ];
    assert_eq!(
        source.scoped_relationships(A, &all, &parent.id).await?.children,
        expected
    );
    let graph = relationship_graph(&b_js, B).await?;
    assert_eq!(graph.relationships(&format!("{A}/{}", parent.id)).children, expected);
    for child in [&first, &second, &third] {
        assert_eq!(
            destination.scoped_relationships(B, &all, &child.id).await?.parent,
            Some(format!("{A}/{}", parent.id))
        );
    }
    Ok(())
}

#[tokio::test]
async fn same_store_moves_are_idempotent_and_keep_child_order() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    boards(&store, &who).await?;
    let parent = store.create_issue(A, &who, data("Parent"), None).await?;
    let first = store.create_issue(A, &who, data("First"), None).await?;
    let second = store.create_issue(A, &who, data("Second"), None).await?;
    for child in [&first, &second] {
        store
            .change_scoped_relationship(
                A,
                &all,
                &child.id,
                RelationshipAction::SetParent {
                    parent: parent.id.clone(),
                    before: None,
                },
            )
            .await?;
    }
    let receipt = store.transfer_issue(A, &all, &parent.id, B, None, "move").await?;
    assert_eq!(
        store.transfer_issue(A, &all, &parent.id, B, None, "move").await?,
        receipt
    );
    store.reconcile_issue_transfers().await?;
    assert_eq!(
        store.scoped_relationships(B, &all, &parent.id).await?.children,
        [format!("{A}/{}", first.id), format!("{A}/{}", second.id)]
    );

    store.transfer_issue(B, &all, &parent.id, A, None, "back").await?;
    let returned = store.scoped_relationships(A, &all, &parent.id).await?;
    assert_eq!(returned.children, [first.id, second.id]);
    assert!(returned.parent.is_none());
    Ok(())
}

#[tokio::test]
async fn duplicate_references_follow_a_moved_canonical_issue() -> Result<()> {
    let (broker_a, broker_b) = tokio::join!(common::Server::start(), common::Server::start());
    let a_js = broker_a.jetstream().await;
    let source = Store::open(a_js)
        .await?
        .with_board_routes([(B.to_owned(), broker_b.jetstream().await)])?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    boards(&source, &who).await?;
    let canonical = source.create_issue(A, &who, data("Canonical"), None).await?;
    let duplicate = source.create_issue(A, &who, data("Duplicate"), None).await?;
    source
        .change_scoped_relationship(
            A,
            &all,
            &duplicate.id,
            RelationshipAction::MarkDuplicate {
                canonical: canonical.id.clone(),
            },
        )
        .await?;

    source.transfer_issue(A, &all, &canonical.id, B, None, "move").await?;

    let remaining = source.scoped_relationships(A, &all, &duplicate.id).await?;
    assert_eq!(remaining.duplicate_of, Some(format!("{B}/{}", canonical.id)));
    Ok(())
}

#[tokio::test]
async fn removals_on_the_destination_survive_moving_back() -> Result<()> {
    let (broker_a, broker_b) = tokio::join!(common::Server::start(), common::Server::start());
    let a_js = broker_a.jetstream().await;
    let b_js = broker_b.jetstream().await;
    let source = Store::open(a_js.clone())
        .await?
        .with_board_routes([(B.to_owned(), b_js.clone())])?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    Box::pin(boards(&source, &who)).await?;
    let parent = Box::pin(source.create_issue(A, &who, data("Parent"), None)).await?;
    let child = Box::pin(source.create_issue(A, &who, data("Child"), None)).await?;
    let related = Box::pin(source.create_issue(A, &who, data("Related"), None)).await?;
    let blocker = Box::pin(source.create_issue(A, &who, data("Blocker"), None)).await?;
    let blocked = Box::pin(source.create_issue(A, &who, data("Blocked"), None)).await?;
    let sibling = Box::pin(source.create_issue(A, &who, data("Sibling"), None)).await?;
    let destination_related = Box::pin(source.create_issue(A, &who, data("Destination related"), None)).await?;
    let destination_child = Box::pin(source.create_issue(A, &who, data("Destination child"), None)).await?;
    let destination_blocker = Box::pin(source.create_issue(A, &who, data("Destination blocker"), None)).await?;
    for (issue, action) in [
        (
            &child,
            RelationshipAction::SetParent {
                parent: parent.id.clone(),
                before: None,
            },
        ),
        (
            &sibling,
            RelationshipAction::SetParent {
                parent: parent.id.clone(),
                before: None,
            },
        ),
        (
            &child,
            RelationshipAction::AddRelated {
                issue_id: related.id.clone(),
            },
        ),
        (
            &child,
            RelationshipAction::AddBlockedBy {
                blocker: blocker.id.clone(),
            },
        ),
        (
            &child,
            RelationshipAction::AddBlocks {
                blocked: blocked.id.clone(),
            },
        ),
    ] {
        source.change_scoped_relationship(A, &all, &issue.id, action).await?;
    }

    source.transfer_issue(A, &all, &child.id, B, None, "out").await?;
    source
        .change_scoped_relationship(
            A,
            &all,
            &destination_related.id,
            RelationshipAction::AddRelated {
                issue_id: format!("{B}/{}", child.id),
            },
        )
        .await?;
    source
        .change_scoped_relationship(
            A,
            &all,
            &destination_child.id,
            RelationshipAction::SetParent {
                parent: format!("{B}/{}", child.id),
                before: None,
            },
        )
        .await?;
    source
        .change_scoped_relationship(
            A,
            &all,
            &destination_blocker.id,
            RelationshipAction::AddBlocks {
                blocked: format!("{B}/{}", child.id),
            },
        )
        .await?;

    let destination = source.scoped_to_board(B).await?;
    assert_eq!(
        destination.scoped_relationships(B, &all, &child.id).await?.parent,
        Some(format!("{A}/{}", parent.id))
    );
    for action in [
        RelationshipAction::RemoveParent,
        RelationshipAction::RemoveRelated {
            issue_id: format!("{A}/{}", related.id),
        },
        RelationshipAction::RemoveBlockedBy {
            blocker: format!("{A}/{}", blocker.id),
        },
        RelationshipAction::RemoveBlocks {
            blocked: format!("{A}/{}", blocked.id),
        },
    ] {
        destination
            .change_scoped_relationship(B, &all, &child.id, action)
            .await?;
    }
    let detached = destination.scoped_relationships(B, &all, &child.id).await?;
    assert!(detached.parent.is_none());
    assert!(detached.related.is_empty());
    assert!(detached.blocked_by.is_empty());
    assert!(detached.blocks.is_empty());

    let receipt = source.transfer_issue(B, &all, &child.id, A, None, "back").await?;

    let returned = source.scoped_relationships(A, &all, &child.id).await?;
    assert!(returned.parent.is_none());
    assert!(returned.children.contains(&destination_child.id));
    assert!(returned.related.contains(&destination_related.id));
    assert!(!returned.related.contains(&related.id));
    assert!(returned.blocked_by.contains(&destination_blocker.id));
    assert!(!returned.blocked_by.contains(&blocker.id));
    assert!(!returned.blocks.contains(&blocked.id));
    let parent_view = source.scoped_relationships(A, &all, &parent.id).await?;
    assert!(!parent_view.children.contains(&child.id));
    assert!(parent_view.children.contains(&sibling.id));

    assert_eq!(
        source.transfer_issue(B, &all, &child.id, A, None, "back").await?,
        receipt
    );
    Box::pin(source.reconcile_issue_transfers()).await?;
    let restarted = Store::open(a_js).await?.with_board_routes([(B.to_owned(), b_js)])?;
    let replayed = restarted.scoped_relationships(A, &all, &child.id).await?;
    assert!(replayed.parent.is_none());
    assert!(replayed.children.contains(&destination_child.id));
    assert!(replayed.related.contains(&destination_related.id));
    assert!(!replayed.related.contains(&related.id));
    assert!(replayed.blocked_by.contains(&destination_blocker.id));
    assert!(!replayed.blocked_by.contains(&blocker.id));
    assert!(!replayed.blocks.contains(&blocked.id));
    Ok(())
}

#[tokio::test]
async fn returning_through_a_third_board_does_not_leave_a_stale_child_coordinate() -> Result<()> {
    let (broker_a, broker_b, broker_c) = tokio::join!(
        common::Server::start(),
        common::Server::start(),
        common::Server::start()
    );
    let source = Store::open(broker_a.jetstream().await).await?.with_board_routes([
        (B.to_owned(), broker_b.jetstream().await),
        (C.to_owned(), broker_c.jetstream().await),
    ])?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    boards(&source, &who).await?;
    source
        .for_board(C)
        .await?
        .mutate_board(C, &who, BoardAction::Create { name: C.into() })
        .await?;
    let parent = source.create_issue(A, &who, data("Parent"), None).await?;
    let child = source.create_issue(A, &who, data("Child"), None).await?;
    source
        .change_scoped_relationship(
            A,
            &all,
            &child.id,
            RelationshipAction::SetParent {
                parent: parent.id.clone(),
                before: None,
            },
        )
        .await?;

    source.transfer_issue(A, &all, &child.id, B, None, "a-to-b").await?;
    source.transfer_issue(B, &all, &child.id, C, None, "b-to-c").await?;
    source.transfer_issue(C, &all, &child.id, A, None, "c-to-a").await?;

    let returned = source.scoped_relationships(A, &all, &child.id).await?;
    assert_eq!(returned.parent, Some(parent.id.clone()));
    let parent_view = source.scoped_relationships(A, &all, &parent.id).await?;
    assert_eq!(parent_view.children, [child.id]);
    Ok(())
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn relocation_finishes_after_a_cycle_and_a_crash_before_quarantine() -> Result<()> {
    let (left, right) = tokio::join!(common::Server::start(), common::Server::start());
    let source_js = left.jetstream().await;
    let target_js = right.jetstream().await;
    let store = Store::open(source_js.clone())
        .await?
        .with_board_routes([(B.to_owned(), target_js.clone())])?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    boards(&store, &who).await?;
    let x = store.create_issue(A, &who, data("X"), None).await?;
    let a = store.create_issue(A, &who, data("A"), None).await?;
    let b = store.create_issue(A, &who, data("B"), None).await?;
    for (blocked, blocker) in [(&x.id, &a.id), (&b.id, &x.id)] {
        store
            .change_scoped_relationship(
                A,
                &all,
                blocked,
                RelationshipAction::AddBlockedBy {
                    blocker: blocker.clone(),
                },
            )
            .await?;
    }
    let a_ref = format!("{A}/{}", a.id);
    let b_ref = format!("{A}/{}", b.id);
    let x_ref = format!("{B}/{}", x.id);
    let existing = RelationshipEvent {
        event: Some(
            board_domain::issue_relationships::v1::DependencyAdded {
                blocked_issue_id: a_ref.clone(),
                blocker_issue_id: b_ref.clone(),
            }
            .into(),
        ),
    };
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Nats-Msg-Id", "019d0000-0000-7000-8000-000000000001");
    headers.insert(trogon_decider_nats::TROGON_EVENT_TYPE, existing.event_type()?);
    target_js
        .publish_with_headers(
            format!("trogonai.board.v1.events.{B}.issue_relationships.relationships"),
            headers,
            existing.encode()?.into(),
        )
        .await?
        .await?;
    let interrupted = INTERRUPT
        .scope(
            CrashAfter::GraphCopy,
            store.transfer_issue(A, &all, &x.id, B, None, "cycle"),
        )
        .await;
    let error = interrupted.unwrap_err();
    assert!(format!("{error:#}").contains("GraphCopy"), "{error:#}");
    drop(store);
    let recovered = Store::open(source_js)
        .await?
        .with_board_routes([(B.to_owned(), target_js.clone())])?;
    recovered.reconcile_issue_transfers().await?;
    let receipt = recovered.transfer_issue(A, &all, &x.id, B, None, "cycle").await?;
    let refused = recovered.readable_transfer_quarantines(&all, &receipt).await?;
    assert_eq!(refused.len(), 1);
    assert_eq!((&refused[0].from_issue_id, &refused[0].to_issue_id), (&x_ref, &a_ref));
    assert_eq!(
        refused[0].conflicting_path_issue_ids,
        [a_ref.clone(), b_ref.clone(), x_ref.clone()]
    );
    let graph = relationship_graph(&target_js, B).await?;
    assert_eq!(graph.relationships(&a_ref).blocked_by, std::slice::from_ref(&b_ref));
    assert_eq!(graph.relationships(&b_ref).blocked_by, std::slice::from_ref(&x_ref));
    assert!(graph.relationships(&x_ref).blocked_by.is_empty());
    recovered.reconcile_issue_transfers().await?;
    assert_eq!(recovered.readable_transfer_quarantines(&all, &receipt).await?, refused);
    Ok(())
}

/// Pauses a parent edit after it reads the new parent, before it checks the old parent.
struct HeldEdit {
    caller: Caller,
    calls: std::sync::atomic::AtomicUsize,
    gate: std::sync::Arc<tokio::sync::Barrier>,
    wait_for_resume: bool,
}

impl BoardCallers for HeldEdit {
    async fn caller(&self, _board: &str) -> Result<Option<Caller>> {
        // The edit asks for the source, the new parent, and then the old parent; the third
        // ask is its last check before the commit.
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2 {
            self.gate.wait().await;
            if self.wait_for_resume {
                self.gate.wait().await;
            }
        }
        Ok(Some(self.caller.clone()))
    }
}

#[tokio::test]
async fn a_parent_edit_racing_the_transfer_lock_is_rejected_or_survives_the_move() -> Result<()> {
    let broker = common::Server::start().await;
    let store = std::sync::Arc::new(Store::open(broker.jetstream().await).await?);
    let who = owner();
    let all = Credentials(who.clone(), None);
    boards(&store, &who).await?;
    for (round, resume_after_transfer) in [true, false, false, false, false].into_iter().enumerate() {
        let child = store.create_issue(A, &who, data("Child"), None).await?;
        let old = store.create_issue(A, &who, data("Old parent"), None).await?;
        let new = store.create_issue(A, &who, data("New parent"), None).await?;
        store
            .change_scoped_relationship(
                A,
                &all,
                &child.id,
                RelationshipAction::SetParent {
                    parent: old.id.clone(),
                    before: None,
                },
            )
            .await?;
        let gate = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let held = HeldEdit {
            caller: who.clone(),
            calls: Default::default(),
            gate: gate.clone(),
            wait_for_resume: resume_after_transfer,
        };
        let transfer = tokio::spawn({
            let (store, who, id) = (store.clone(), who.clone(), child.id.clone());
            async move {
                gate.wait().await;
                let receipt = store
                    .transfer_issue(A, &Credentials(who, None), &id, B, None, &format!("race-{round}"))
                    .await;
                if resume_after_transfer {
                    gate.wait().await;
                }
                receipt
            }
        });
        let edit = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            store.change_scoped_relationship(
                A,
                &held,
                &child.id,
                RelationshipAction::SetParent {
                    parent: new.id.clone(),
                    before: None,
                },
            ),
        )
        .await
        .expect("the held edit finished");
        transfer.await??;
        store.reconcile_issue_transfers().await?;

        let moved = store.scoped_relationships(B, &all, &child.id).await?.parent;
        let child_key = format!("{A}/{}", child.id);
        let new_key = format!("{A}/{}", new.id);
        let committed = relationship_events(&broker.jetstream().await, A)
            .await?
            .iter()
            .any(|event| {
                matches!(&event.event, Some(RelationshipEventCase::ChildPlaced(edge))
                if edge.child_issue_id == child_key && edge.parent_issue_id == new_key)
            });
        assert!(edit.is_err() || committed, "a successful edit must have a placement");
        let expected = if committed { new_key } else { format!("{A}/{}", old.id) };
        assert_eq!(
            moved,
            Some(expected),
            "round {round}: the transfer must preserve committed edits"
        );
        if resume_after_transfer {
            assert!(
                edit.is_err() && !committed,
                "an edit resumed after the move must be rejected before commit"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_parent_deleted_after_gather_can_be_replaced_or_removed() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    boards(&store, &who).await?;
    let old = store.create_issue(A, &who, data("Old parent"), None).await?;
    let set_parent = |parent: &str| RelationshipAction::SetParent {
        parent: parent.into(),
        before: None,
    };
    for replace in [false, true] {
        let child = store.create_issue(A, &who, data("Child"), None).await?;
        let doomed = store.create_issue(A, &who, data("Parent to delete"), None).await?;
        store
            .change_scoped_relationship(A, &all, &child.id, set_parent(&old.id))
            .await?;
        let gate = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let held = HeldEdit {
            caller: who.clone(),
            calls: Default::default(),
            gate: gate.clone(),
            wait_for_resume: true,
        };
        let delete = async {
            gate.wait().await;
            let result = store.delete_issue(A, &who, &doomed.id, doomed.revision).await;
            gate.wait().await;
            result
        };
        let (edit, deletion) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(
                store.change_scoped_relationship(A, &held, &child.id, set_parent(&doomed.id)),
                delete
            )
        })
        .await?;
        deletion?;
        assert!(edit?.parent.is_none());
        let key = format!("{A}/{}", child.id);
        let js = broker.jetstream().await;
        assert_eq!(
            relationship_graph(&js, A).await?.parent(&key),
            Some(format!("{A}/{}", doomed.id).as_str())
        );
        let action = if replace {
            set_parent(&old.id)
        } else {
            RelationshipAction::RemoveParent
        };
        let repaired = store.change_scoped_relationship(A, &all, &child.id, action).await?;
        assert_eq!(repaired.parent, replace.then(|| old.id.clone()));
        assert_eq!(
            relationship_graph(&js, A).await?.parent(&key),
            replace.then(|| format!("{A}/{}", old.id)).as_deref()
        );
    }
    Ok(())
}
