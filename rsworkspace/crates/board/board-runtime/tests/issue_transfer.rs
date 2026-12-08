#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_runtime::issues::suggestions::{Action, CloseReason, Command, Proposal, State};
use board_runtime::issues::transfers::{TransferError, TransferReceipt};
use board_runtime::issues::work::{LinkRequest, WorkKind};
use board_runtime::tasks::{ClaimNext, TaskQueue};

use anyhow::Result;
use board_domain::{
    artifact::{ArtifactKind, ArtifactPatch, ArtifactRequest, NewArtifact},
    board::{AccessContext, BoardAction, Permission, Principal},
    issue::{IssueStatus, NewIssue},
};
use board_domain::{
    issue_catalog::{CatalogEntry, Definition},
    issue_relationships::RelationshipAction,
    thread::{Content, ThreadAction},
};
use board_runtime::{Store, access::Caller, issue_relationships::BoardCallers};
use board_runtime::{
    feed::{EventFilter, Feed, FeedPage, FeedPayload},
    lookup::Lookups,
};

const A: &str = "brd-01jd0000000000000000000050";
const B: &str = "brd-01jd0000000000000000000051";
const TRANSFER_COMMENT: &str = "msg-01jd0000000000000000000050";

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
        body: "history".into(),
        status: IssueStatus::Todo,
        labels: Default::default(),
        assignees: ["owner".into()].into(),
        fields: Default::default(),
        issue_type: None,
        milestone: None,
        tenant: Default::default(),
    }
}
async fn boards(store: &Store, caller: &Caller) -> Result<()> {
    for board in [A, B] {
        store
            .mutate_board(board, caller, BoardAction::Create { name: board.into() })
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn deleting_enrolled_issues_clears_ready_and_claimed_work() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    boards(&store, &who).await?;
    let queue = TaskQueue::open(&store).await?;
    let claimed = store.create_issue(A, &who, data("Claimed fixture"), None).await?;
    store
        .write_message(A, &who, &claimed.id, None, ThreadAction::AttachTask)
        .await?;
    let mut request = ClaimNext {
        actor: who.actor(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60_000,
        wait_ms: 0,
        idempotency_key: "initial".into(),
    };
    assert_eq!(queue.claim_next(A, &request).await?.unwrap().0, claimed.id);
    let ready = store.create_issue(A, &who, data("Ready fixture"), None).await?;
    store
        .write_message(A, &who, &ready.id, None, ThreadAction::AttachTask)
        .await?;
    queue.tick(A).await?;
    store.delete_issue(A, &who, &ready.id, ready.revision).await?;
    store.delete_issue(A, &who, &claimed.id, claimed.revision).await?;
    queue.tick(A).await?;
    let replay = queue.claim_next(A, &request).await.unwrap_err();
    assert!(replay.chain().any(|e| matches!(
        e.downcast_ref::<board_domain::thread::ThreadError>(),
        Some(board_domain::thread::ThreadError::NoThread)
    )));
    request.idempotency_key = "next".into();
    assert!(queue.claim_next(A, &request).await?.is_none());
    Ok(())
}
async fn catalog(store: &Store, who: &Caller) -> Result<()> {
    for board in [A, B] {
        for (name, definition) in [
            ("shared", Definition::Label { color: "123456".into() }),
            (
                "release",
                Definition::Milestone {
                    due_on: Some("2027-01-12".into()),
                    closed: false,
                },
            ),
        ] {
            store
                .change_issue_metadata(
                    board,
                    who,
                    name,
                    0,
                    Some(CatalogEntry {
                        id: name.into(),
                        name: name.into(),
                        description: String::new(),
                        definition,
                        revision: 0,
                    }),
                )
                .await?;
        }
    }
    store
        .change_issue_metadata(
            A,
            who,
            "remove",
            0,
            Some(CatalogEntry {
                id: "remove".into(),
                name: "remove".into(),
                description: String::new(),
                definition: Definition::Label { color: "000000".into() },
                revision: 0,
            }),
        )
        .await?;
    Ok(())
}
async fn reply(store: &Store, who: &Caller, board: &str, thread: &str, id: &str, body: &str) -> Result<()> {
    store
        .write_message(
            board,
            who,
            thread,
            Some(id.into()),
            ThreadAction::Reply {
                no_sync: None,
                reply_to: None,
                id: id.into(),
                after: None,
                labels: Default::default(),
                content: Content {
                    markdown: body.into(),
                    ..Default::default()
                },
            },
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn moving_to_the_parent_board_preserves_both_sides_of_the_relationship() -> Result<()> {
    let (broker_a, broker_b) = tokio::join!(common::Server::start(), common::Server::start());
    let source = Store::open(broker_a.jetstream().await)
        .await?
        .with_board_routes([(B.to_owned(), broker_b.jetstream().await)])?;
    let who = owner();
    let callers = Credentials(who.clone(), None);
    for board in [A, B] {
        source
            .for_board(board)
            .await?
            .mutate_board(board, &who, BoardAction::Create { name: board.into() })
            .await?;
    }
    let child = source.create_issue(A, &who, data("Child"), None).await?;
    let parent = source
        .for_board(B)
        .await?
        .create_issue(B, &who, data("Parent"), None)
        .await?;
    let linked = source
        .change_scoped_relationship(
            A,
            &callers,
            &child.id,
            RelationshipAction::SetParent {
                parent: format!("{B}/{}", parent.id),
                before: None,
            },
        )
        .await?;
    assert_eq!(linked.parent, Some(format!("{B}/{}", parent.id)));

    source
        .transfer_issue(A, &callers, &child.id, B, None, "reunite")
        .await?;
    drop(source);
    drop(broker_a);
    let destination = Store::open(broker_b.jetstream().await).await?;
    assert_eq!(
        destination.issue_relationships(B, &who, &child.id).await?.parent,
        Some(parent.id.clone())
    );
    assert_eq!(
        destination.issue_relationships(B, &who, &parent.id).await?.children,
        [child.id]
    );
    Ok(())
}

#[tokio::test]
async fn a_transfer_preserves_identity_and_artifact_history_and_hides_the_old_coordinate() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let caller = owner();
    let all = Credentials(caller.clone(), None);
    let source_only = Credentials(caller.clone(), Some(A));
    boards(&store, &caller).await?;
    catalog(&store, &caller).await?;
    let parent = store.create_issue(B, &caller, data("Parent"), None).await?;
    let mut original = data("Transfer");
    original.labels = ["shared".to_owned(), "remove".to_owned()].into();
    original.milestone = Some("release".into());
    let id = store.create_issue(A, &caller, original, None).await?.id;
    store
        .change_scoped_relationship(
            A,
            &all,
            &id,
            RelationshipAction::SetParent {
                parent: format!("{B}/1"),
                before: None,
            },
        )
        .await?;
    let comment = TRANSFER_COMMENT;
    reply(&store, &caller, A, &id, comment, "before transfer").await?;
    store
        .mutate_issue_artifact(
            A,
            &caller,
            &id,
            ArtifactRequest::Create(NewArtifact {
                name: "Plan".into(),
                kind: ArtifactKind::Plan,
                body: "Preserve this revision".into(),
            }),
            None,
        )
        .await?;
    assert!(
        store
            .transfer_issue(A, &source_only, "1", B, Some(1), "move")
            .await
            .is_err()
    );
    let receipt = store.transfer_issue(A, &all, "1", B, Some(1), "move").await?;
    assert_eq!(receipt.destination.number, 2);
    assert_eq!(receipt.source.number, 1);
    let restarted = Store::open(js).await?;
    tokio::spawn(verify_transferred_history(
        restarted,
        caller,
        all,
        source_only,
        id,
        parent.id,
        receipt,
    ))
    .await?
}

async fn verify_transferred_history(
    restarted: Store,
    caller: Caller,
    all: Credentials,
    source_only: Credentials,
    id: String,
    parent_id: String,
    receipt: TransferReceipt,
) -> Result<()> {
    let comment = TRANSFER_COMMENT;
    assert_eq!(
        restarted.transfer_issue(A, &all, "1", B, Some(1), "move").await?,
        receipt
    );
    assert_eq!(restarted.get_scoped_issue(B, &all, "2").await?.id, id);
    assert!(restarted.list_issues(A, &caller).await?.is_empty());
    assert_eq!(
        restarted.get_issue_artifact(B, &caller, &id, 1).await?.content.body,
        "Preserve this revision"
    );
    assert!(restarted.get_issue_artifact(A, &caller, &id, 1).await.is_err());
    assert!(restarted.read_thread(A, &caller, &id).await.is_err());
    let update = ArtifactRequest::Update {
        number: 1,
        expected: Some(1),
        patch: ArtifactPatch {
            name: None,
            body: Some("Destination revision".into()),
        },
    };
    restarted
        .mutate_issue_artifact(B, &caller, &id, update, Some("revise"))
        .await?;
    assert_eq!(
        restarted.artifact_version(B, &caller, &id, 1, 1).await?.content.body,
        "Preserve this revision"
    );
    assert_eq!(
        restarted.artifact_version(B, &caller, &id, 1, 2).await?.content.body,
        "Destination revision"
    );
    assert!(restarted.read_thread(B, &caller, &id).await?.root().is_some());
    assert_eq!(
        restarted.resolve_issue_location(A, &all, "1").await?,
        receipt.destination
    );
    assert!(restarted.resolve_issue_location(A, &source_only, "1").await.is_err());
    let moved = restarted.get_issue(B, &caller, &id).await?;
    assert_eq!(moved.data.labels, ["shared".to_string()].into());
    assert_eq!(moved.data.milestone.as_deref(), Some("release"));
    assert_eq!(moved.data.assignees, ["owner".to_string()].into());
    assert_eq!(
        restarted.issue_relationships(B, &caller, &parent_id).await?.children,
        std::slice::from_ref(&id)
    );
    assert!(restarted.issue_relationships(B, &caller, &id).await?.parent.is_some());
    let lookup = Lookups::open(&restarted).await?;
    assert!(lookup.issue_comment(A, &caller, comment).await?.is_none());
    let (comments, _) = Box::pin(lookup.issue_comments(B, None, 20, || async { Ok(caller.clone()) })).await?;
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].issue_number, 2);
    assert_eq!(comments[0].message.id, comment);
    assert!(lookup.message(A, &caller.access, comment).await?.is_none());
    assert_eq!(lookup.message(B, &caller.access, comment).await?.unwrap().thread, id);
    reply(
        &restarted,
        &caller,
        B,
        &id,
        "msg-01jd0000000000000000000052",
        "after transfer",
    )
    .await?;
    assert_eq!(restarted.read_thread(B, &caller, &id).await?.messages.len(), 3);
    let filter = EventFilter {
        thread: Some(id.clone()),
        ..Default::default()
    };
    let feed = Feed::new(&restarted);
    let history = feed
        .read_scoped(
            B,
            &caller.access,
            FeedPage {
                after: None,
                limit: 100,
            },
            &filter,
            || async { Ok(caller.access.clone()) },
            Some(&all),
        )
        .await?;
    assert!(
        history
            .iter()
            .any(|e| matches!(&e.event,FeedPayload::Thread(t) if t.message.id==comment))
    );
    assert!(
        history.iter().any(
            |e| matches!(&e.event,FeedPayload::Issue{kind,status_change:None,current_status:Some(status),..} if kind=="issue.transferred_in" && status.id==2)
        )
    );
    assert!(
        history
            .iter()
            .any(|e| matches!(&e.event,FeedPayload::Issue{kind,..} if kind=="issue.created"))
    );
    let old = feed
        .read_scoped(
            A,
            &caller.access,
            FeedPage {
                after: None,
                limit: 100,
            },
            &filter,
            || async { Ok(caller.access.clone()) },
            Some(&source_only),
        )
        .await?;
    assert!(old.is_empty(), "{old:?}");
    let cursor = &history.last().unwrap().cursor;
    assert!(feed.read(A, &caller.access, Some(cursor), &filter, 10).await.is_err());
    restarted
        .mutate_board(
            B,
            &caller,
            BoardAction::Revoke {
                grant_id: "creator".into(),
            },
        )
        .await?;
    assert!(restarted.resolve_issue_location(A, &all, "1").await.is_err());
    assert!(
        restarted
            .transfer_issue(A, &all, "1", B, Some(1), "move")
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn enrolled_lease_and_racing_transfer_leave_exactly_one_destination_number() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let other = Store::open(js).await?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    boards(&store, &who).await?;
    let blocked = store.create_issue(A, &who, data("Worker"), None).await?;
    store
        .write_message(A, &who, &blocked.id, None, ThreadAction::AttachTask)
        .await?;
    let queue = TaskQueue::open(&store).await?;
    let claim = ClaimNext {
        actor: "worker".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60_000,
        wait_ms: 0,
        idempotency_key: "claim".into(),
    };
    assert_eq!(queue.claim_next(A, &claim).await?.unwrap().0, blocked.id);
    let leased = store.read_thread(A, &who, &blocked.id).await?.task().cloned();
    let err = store
        .transfer_issue(A, &all, &blocked.id, B, None, "blocked")
        .await
        .unwrap_err();
    assert!(err.is::<TransferError>());
    assert_eq!(store.read_thread(A, &who, &blocked.id).await?.task(), leased.as_ref());
    assert!(store.list_issues(B, &who).await?.is_empty());
    let good = store.create_issue(A, &who, data("Transferable"), None).await?;
    let (first, second) = tokio::join!(
        store.transfer_issue(A, &all, &good.id, B, Some(1), "same"),
        other.transfer_issue(A, &all, &good.id, B, Some(1), "same")
    );
    assert_eq!(first?, second?);
    assert_eq!(store.list_issues(B, &who).await?[0].number, 1);
    store
        .write_message(B, &who, &good.id, None, ThreadAction::AttachTask)
        .await?;
    let destination_claim = ClaimNext {
        actor: "destination-worker".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60_000,
        wait_ms: 0,
        idempotency_key: "new claim".into(),
    };
    assert_eq!(queue.claim_next(B, &destination_claim).await?.unwrap().0, good.id);
    let another = store.create_issue(B, &who, data("Next"), None).await?;
    assert_eq!(another.number, 2);
    let next = store.create_issue(A, &who, data("Race with edit"), None).await?;
    let (edit, moved) = tokio::join!(
        store.update_issue(
            A,
            &who,
            &next.id,
            Some(1),
            vec![board_domain::issue::IssueChange::Title("Changed".into())],
            None
        ),
        other.transfer_issue(A, &all, &next.id, B, Some(1), "race")
    );
    assert_ne!(edit.is_ok(), moved.is_ok());
    let source = store.list_issues(A, &who).await?;
    let target = store.list_issues(B, &who).await?;
    assert_eq!(source.iter().chain(&target).filter(|i| i.id == next.id).count(), 1);
    Ok(())
}

#[tokio::test]
async fn linked_work_remains_on_the_source_and_aliases_follow_a_return_transfer() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let caller = owner();
    let all = Credentials(caller.clone(), None);
    boards(&store, &caller).await?;
    let linked = store.create_issue(A, &caller, data("Linked"), None).await?;
    let task = "thr-01jd0000000000000000000001";
    store
        .write_message(
            A,
            &caller,
            task,
            None,
            ThreadAction::CreateTask {
                channel: "dev".into(),
                content: Content {
                    markdown: "Review".into(),
                    ..Default::default()
                },
                labels: Default::default(),
                needs: Default::default(),
                assignee: Some(caller.actor()),
            },
        )
        .await?;
    let request = LinkRequest {
        issue_id: &linked.id,
        task_id: task,
        kind: WorkKind::Review,
        closes_issue: false,
        if_revision: linked.revision,
    };
    let link = store
        .link_issue_work(A, &caller, request, async |_, _, _| Ok(owner()))
        .await?;
    let err = store
        .transfer_issue(A, &all, &linked.id, B, None, "blocked-link")
        .await
        .unwrap_err();
    assert!(matches!(
        err.downcast_ref::<TransferError>(),
        Some(TransferError::LinkedWork)
    ));
    assert_eq!(store.list_issue_work(A, &caller, &linked.id).await?, [link]);
    catalog(&store, &caller).await?;
    store
        .change_issue_metadata(
            B,
            &caller,
            "release",
            1,
            Some(CatalogEntry {
                id: "release".into(),
                name: "release".into(),
                description: String::new(),
                definition: Definition::Milestone {
                    due_on: Some("2027-02-12".into()),
                    closed: false,
                },
                revision: 0,
            }),
        )
        .await?;
    let mut trip_data = data("Round trip");
    trip_data.milestone = Some("release".into());
    let trip = store.create_issue(A, &caller, trip_data, None).await?;
    let first = store.transfer_issue(A, &all, &trip.id, B, None, "out").await?;
    assert_eq!(first.destination.number, 1);
    assert!(store.get_issue(B, &caller, &trip.id).await?.data.milestone.is_none());
    let second = store.transfer_issue(B, &all, &trip.id, A, None, "back").await?;
    assert_eq!(second.destination.number, 3);
    assert_eq!(store.resolve_issue_location(A, &all, "2").await?, second.destination);
    assert_eq!(store.resolve_issue_location(B, &all, "1").await?, second.destination);
    Ok(())
}

#[tokio::test]
async fn destination_reply_ids_stay_unique_when_posting_races_a_transfer() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let other = Store::open(js).await?;
    let caller = owner();
    let all = Credentials(caller.clone(), None);
    boards(&store, &caller).await?;
    let already = store.create_issue(B, &caller, data("Native"), None).await?;
    let source = store.create_issue(A, &caller, data("Has collision"), None).await?;
    let duplicate = "msg-01jd0000000000000000000001";
    reply(&store, &caller, A, &source.id, duplicate, "Source").await?;
    reply(&store, &caller, B, &already.id, duplicate, "Destination").await?;
    let rejected = store
        .transfer_issue(A, &all, &source.id, B, None, "collision")
        .await
        .unwrap_err();
    assert!(matches!(
        rejected.downcast_ref::<TransferError>(),
        Some(TransferError::MessageConflict)
    ));
    let other_source = store.create_issue(A, &caller, data("Concurrent"), None).await?;
    let contested = "msg-01jd0000000000000000000002";
    reply(&store, &caller, A, &other_source.id, contested, "Source").await?;
    let (moved, posted) = tokio::join!(
        store.transfer_issue(A, &all, &other_source.id, B, None, "race"),
        reply(&other, &caller, B, &already.id, contested, "Destination")
    );
    assert_ne!(moved.is_ok(), posted.is_ok(), "move={moved:?}, post={posted:?}");
    let index = Lookups::open(&store).await?;
    let thread = index.message(B, &caller.access, contested).await?.unwrap().thread;
    assert_eq!(thread, if moved.is_ok() { other_source.id } else { already.id });
    Ok(())
}

#[tokio::test]
async fn triage_history_keeps_duplicate_targets_scoped_and_revalidates_pending_labels() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let caller = owner();
    let all = Credentials(caller.clone(), None);
    let only_b = Credentials(caller.clone(), Some(B));
    boards(&store, &caller).await?;
    catalog(&store, &caller).await?;
    let canonical = store.create_issue(A, &caller, data("Original"), None).await?;
    let issue = store.create_issue(A, &caller, data("Triage"), None).await?;
    let propose = |action| {
        Command::Propose(Proposal {
            action,
            confidence: None,
            rationale: None,
        })
    };
    let label = store
        .change_issue_suggestion(
            A,
            &all,
            &issue.id,
            propose(Action::AddLabel("remove".into())),
            Some("label"),
            async |_, _| Ok(false),
        )
        .await?;
    let duplicate = store
        .change_issue_suggestion(
            A,
            &all,
            &issue.id,
            propose(Action::CloseIssue(CloseReason::Duplicate(canonical.id.clone()))),
            Some("dup"),
            async |_, _| Ok(false),
        )
        .await?;
    store.transfer_issue(A, &all, &issue.id, B, None, "move").await?;
    let store = Store::open(js).await?;
    let suggestions = store.list_issue_suggestions(B, &all, &issue.id, None, None).await?;
    assert_eq!(suggestions.len(), 2);
    let visible = store.list_issue_suggestions(B, &only_b, &issue.id, None, None).await?;
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, label.id);
    assert_eq!(visible[0].state, State::Invalidated);
    let moved = suggestions.iter().find(|s| s.id == duplicate.id).unwrap();
    assert_eq!(
        moved.proposal.action,
        Action::CloseIssue(CloseReason::Duplicate(format!("{A}/{}", canonical.id)))
    );
    assert!(
        store
            .change_issue_suggestion(
                B,
                &only_b,
                &issue.id,
                Command::Approve(duplicate.id.clone()),
                None,
                async |_, _| Ok(false)
            )
            .await
            .is_err()
    );
    let approved = store
        .change_issue_suggestion(
            B,
            &all,
            &issue.id,
            Command::Approve(duplicate.id),
            Some("approve"),
            async |_, _| Ok(false),
        )
        .await?;
    assert_eq!(approved.state, State::Approved);
    Ok(())
}

#[path = "issue_transfer/saga.rs"]
mod saga_tests;

#[path = "issue_transfer/snapshots.rs"]
mod snapshot_tests;

#[path = "issue_transfer/admission.rs"]
mod admission_tests;

#[tokio::test]
async fn old_departure_without_a_plan_retires_source_content() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let who = owner();
    boards(&store, &who).await?;
    let issue = store.create_issue(A, &who, data("old departure"), None).await?;
    let receipt = store
        .transfer_issue(A, &Credentials(who, None), &issue.id, B, None, "old-departure")
        .await?;
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let process = format!("trogonai.board.v1.events.{A}.issue_transfer.{}", receipt.transfer_id);
    let content = format!("trogonai.board.v1.events.{A}.transfer_content.{}", issue.id);
    // Retain the old binary's durable ledger and remove everything it could not have written before the crash.
    stream.purge().filter(process).await?;
    stream.purge().filter(content.clone()).await?;
    drop(store);
    let recovered = Store::open(js).await?;
    recovered.reconcile_issue_transfers().await?;
    let retired = stream.get_last_raw_message_by_subject(&content).await;
    assert!(retired.is_ok(), "the old departure left source content active");
    let retired = retired?;
    recovered.reconcile_issue_transfers().await?;
    assert_eq!(
        stream.get_last_raw_message_by_subject(&content).await?.sequence,
        retired.sequence
    );
    Ok(())
}

#[path = "issue_transfer/legacy_deletion.rs"]
mod legacy_deletion_tests;

#[cfg(feature = "test-support")]
mod pending_task_deletion {
    use super::*;
    use board_domain::{task::TaskCommand, thread::ThreadCommand};
    use board_runtime::tasks::TaskInterruption;

    async fn enrolled(store: &Store, who: &Caller, title: &str) -> Result<board_domain::issue::Issue> {
        let issue = store.create_issue(A, who, data(title), None).await?;
        store
            .write_message(A, who, &issue.id, None, ThreadAction::AttachTask)
            .await?;
        Ok(issue)
    }

    #[tokio::test]
    async fn pending_task_deletion_releases_pin() -> Result<()> {
        let server = common::Server::start().await;
        let store = Store::open(server.jetstream().await).await?;
        let who = owner();
        boards(&store, &who).await?;
        let doomed = enrolled(&store, &who, "pinned").await?;
        let mut interrupted = TaskQueue::open(&store).await?;
        interrupted.interrupt_at(TaskInterruption::AfterPin);
        let request = ClaimNext {
            actor: who.actor(),
            channel: "dev".into(),
            labels: Default::default(),
            lease_ms: 60000,
            wait_ms: 0,
            idempotency_key: "recover".into(),
        };
        assert!(
            interrupted
                .claim_next(A, &request)
                .await
                .unwrap_err()
                .to_string()
                .contains("interrupted after claim pin")
        );
        store.delete_issue(A, &who, &doomed.id, doomed.revision).await?;
        let next = enrolled(&store, &who, "next").await?;
        let outcome = TaskQueue::open(&store).await?.claim_next(A, &request).await;
        assert!(
            matches!(outcome, Ok(Some((ref id, _))) if id == &next.id),
            "{outcome:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn pending_task_deletion_settles_expiry() -> Result<()> {
        let server = common::Server::start().await;
        let store = Store::open(server.jetstream().await).await?;
        let who = owner();
        boards(&store, &who).await?;
        let doomed = enrolled(&store, &who, "expiring").await?;
        store
            .write_message(
                A,
                &who,
                &doomed.id,
                None,
                ThreadAction::Task {
                    command: TaskCommand::Claim { lease_ms: 10 },
                    now_ms: 1,
                },
            )
            .await?;
        let mut interrupted = TaskQueue::open(&store).await?;
        interrupted.interrupt_at(TaskInterruption::AfterExpiryPlan);
        assert!(
            interrupted
                .tick(A)
                .await
                .unwrap_err()
                .to_string()
                .contains("interrupted after expiry plan")
        );
        store.delete_issue(A, &who, &doomed.id, doomed.revision).await?;
        let result = TaskQueue::open(&store).await?.tick(A).await;
        assert!(result.is_ok(), "{result:?}");
        Ok(())
    }

    #[tokio::test]
    async fn pending_task_deletion_abandons_graph_proposal() -> Result<()> {
        let server = common::Server::start().await;
        let store = Store::open(server.jetstream().await).await?;
        let who = owner();
        boards(&store, &who).await?;
        let doomed = enrolled(&store, &who, "dependent").await?;
        let need = enrolled(&store, &who, "prerequisite").await?;
        let command = ThreadCommand {
            actor: who.actor(),
            actor_profile: None,
            actor_is_workload: false,
            can_write_locked: false,
            thread_id: doomed.id.clone(),
            idempotency_key: Some("edit".into()),
            action: ThreadAction::Task {
                command: TaskCommand::SetNeeds {
                    needs: [need.id].into(),
                    completed: Default::default(),
                },
                now_ms: 1,
            },
        };
        let mut interrupted = TaskQueue::open(&store).await?;
        interrupted.interrupt_at(TaskInterruption::AfterProposal);
        assert!(
            interrupted
                .interruptible_graph_command(A, &command)
                .await
                .unwrap_err()
                .to_string()
                .contains("interrupted after graph")
        );
        store.delete_issue(A, &who, &doomed.id, doomed.revision).await?;
        let result = TaskQueue::open(&store).await?.tick(A).await;
        assert!(result.is_ok(), "{result:?}");
        let graph = format!("trogonai.board.v1.events.{A}.task_graph.graph");
        let record = server
            .jetstream()
            .await
            .get_stream("BOARD_EVENTS")
            .await?
            .get_last_raw_message_by_subject(&graph)
            .await?;
        assert_eq!(
            record.headers.get("Trogon-Event-Type").map(|v| v.as_str()),
            Some("trogonai.board.tasks.v1.TaskNeedsAbandoned")
        );
        let abandoned = <trogonai_proto::board::tasks::v1::TaskNeedsAbandoned as buffa::Message>::decode_from_slice(
            &record.payload,
        )?;
        assert_eq!(abandoned.reason, "deleted");
        Ok(())
    }
}
