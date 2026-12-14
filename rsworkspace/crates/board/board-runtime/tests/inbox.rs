#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::{
    board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal},
    inbox::InboxOwner,
    issue::{IssueChange, IssueStatus, NewIssue},
    thread::{Content, ThreadAction},
};
use board_runtime::{
    Store,
    access::Caller,
    inbox::{InboxReadOptions, PendingReviewRequest},
};

const BOARD: &str = "brd-01jd0000000000000000000000";

fn caller(id: &str, workload: bool) -> Caller {
    let id = id.to_owned().try_into().unwrap();
    Caller {
        access: AccessContext {
            github: None,
            principal: if workload {
                Principal::Workload(id)
            } else {
                Principal::Person(id)
            },
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            groups: Default::default(),
            delegated_cap: None,
        },
        profile: None,
        profile_details: None,
        credential_until: None,
        can_create_board: true,
    }
}

async fn grant(store: &Store, owner: &Caller, id: &str, principal: Principal) -> anyhow::Result<()> {
    store
        .mutate_board(
            BOARD,
            owner,
            BoardAction::Grant(Grant {
                id: id.into(),
                pattern: "*".to_owned().try_into()?,
                grantee: Grantee::Individual(principal),
                permissions: [Permission::Read, Permission::Post].into(),
            }),
        )
        .await?;
    Ok(())
}

async fn create_issue(store: &Store, owner: &Caller) -> anyhow::Result<board_domain::issue::Issue> {
    store
        .create_issue(
            BOARD,
            owner,
            NewIssue {
                channel: "eng".parse()?,
                title: "Review the release".into(),
                body: String::new(),
                status: IssueStatus::Todo,
                assignees: Default::default(),
                labels: Default::default(),
                fields: Default::default(),
                issue_type: None,
                milestone: None,
                tenant: Default::default(),
            },
            None,
        )
        .await
}

async fn comment(store: &Store, owner: &Caller, issue: &str, key: &str, text: &str) -> anyhow::Result<String> {
    Ok(store
        .write_message(
            BOARD,
            owner,
            issue,
            Some(key.into()),
            ThreadAction::Reply {
                id: String::new(),
                no_sync: None,
                reply_to: None,
                after: None,
                content: Content {
                    markdown: text.into(),
                    ..Default::default()
                },
                labels: Default::default(),
            },
        )
        .await?
        .message_id)
}

#[tokio::test]
async fn mention_and_subscription_group_once_per_recipient_and_survive_restart() -> anyhow::Result<()> {
    let broker = common::Server::start_restartable().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller("owner", false);
    let observer = caller("observer", false);
    let agent = caller("agent", true);
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Inbox".into() })
        .await?;
    grant(&store, &owner, "observer", observer.access.principal.clone()).await?;
    grant(&store, &owner, "agent", agent.access.principal.clone()).await?;
    let issue = create_issue(&store, &owner).await?;
    store.set_subscription(BOARD, &observer, &issue.id, true).await?;
    let first = comment(&store, &owner, &issue.id, "one", "Please review @observer and @agent").await?;

    let observer_view = store.sync_inbox(BOARD, &observer).await?;
    let item = &observer_view.items[&issue.id];
    assert_eq!(item.revision, 1);
    assert_eq!(item.reasons.len(), 2);
    assert!(item.reasons.contains_key("mention"));
    assert!(item.reasons.contains_key("subscription"));
    assert_eq!(observer_view.unread_count_at(0), 1);

    let agent_view = store.sync_inbox(BOARD, &agent).await?;
    assert_eq!(agent_view.unread_count_at(0), 1);
    assert_eq!(agent_view.items[&issue.id].reasons.len(), 1);

    store
        .acknowledge_inbox(BOARD, &observer, &issue.id, Some(1), None)
        .await?;
    assert_eq!(
        store
            .read_inbox(BOARD, &observer, InboxReadOptions::default(), 0)
            .await?
            .unread_count,
        0
    );
    assert_eq!(
        store
            .read_inbox(BOARD, &agent, InboxReadOptions::default(), 0)
            .await?
            .unread_count,
        1
    );

    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    let observer_after = store.sync_inbox(BOARD, &observer).await?;
    let agent_after = store.sync_inbox(BOARD, &agent).await?;
    assert_eq!(observer_after.unread_count_at(0), 0);
    assert_eq!(agent_after.unread_count_at(0), 1);
    assert_eq!(
        agent_after.items[&issue.id].reasons["mention"].comment_id.as_deref(),
        Some(first.as_str())
    );
    Ok(())
}

#[tokio::test]
async fn acknowledgement_through_eight_retains_nine_and_exact_comment_link() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller("owner", false);
    let observer = caller("observer", false);
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Inbox".into() })
        .await?;
    grant(&store, &owner, "observer", observer.access.principal.clone()).await?;
    let issue = create_issue(&store, &owner).await?;
    store.set_subscription(BOARD, &observer, &issue.id, true).await?;
    let mut comments = Vec::new();
    for index in 1..=9 {
        let text = if index == 9 {
            "ordinary update".to_owned()
        } else {
            format!("@observer update {index}")
        };
        comments.push(comment(&store, &owner, &issue.id, &format!("comment-{index}"), &text).await?);
    }
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(state.items[&issue.id].revision, 9);
    store
        .acknowledge_inbox(BOARD, &observer, &issue.id, Some(8), None)
        .await?;
    let view = store
        .read_inbox(BOARD, &observer, InboxReadOptions::default(), 0)
        .await?;
    assert_eq!(view.unread_count, 1);
    assert_eq!(view.items[0].revision, 9);
    assert_eq!(view.items[0].comment_id.as_deref(), Some(comments[8].as_str()));
    assert_eq!(view.items[0].reasons.len(), 1);
    assert_eq!(view.items[0].reasons[0].kind, "subscription");
    assert!(view.items[0].link.contains(&format!("message={}", comments[8])));
    Ok(())
}

#[tokio::test]
async fn assignment_review_reminder_snooze_and_retraction_are_durable() -> anyhow::Result<()> {
    let broker = common::Server::start_restartable().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller("owner", false);
    let observer = caller("observer", false);
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Inbox".into() })
        .await?;
    grant(&store, &owner, "observer", observer.access.principal.clone()).await?;
    let issue = create_issue(&store, &owner).await?;
    store
        .update_issue(
            BOARD,
            &owner,
            &issue.id,
            Some(issue.revision),
            vec![IssueChange::Assignees(["observer".to_owned()].into())],
            None,
        )
        .await?;
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert!(state.items[&issue.id].reasons.contains_key("assignment"));

    let recipient = InboxOwner {
        principal: observer.access.principal.clone(),
        profile: None,
        actor: observer.actor(),
    };
    store
        .record_pending_review_request(PendingReviewRequest {
            board: BOARD.into(),
            issue_id: issue.id.clone(),
            recipient: recipient.clone(),
            source_id: "task-review-1".into(),
            revision: 7,
            requested_by: owner.actor(),
            preview: "Review requested".into(),
        })
        .await?;
    store
        .record_pending_review_request(PendingReviewRequest {
            board: BOARD.into(),
            issue_id: issue.id.clone(),
            recipient: recipient.clone(),
            source_id: "task-review-1".into(),
            revision: 7,
            requested_by: owner.actor(),
            preview: "Review requested".into(),
        })
        .await?;
    let state = store.inbox_state(BOARD, &recipient).await?;
    assert!(state.items[&issue.id].reasons.contains_key("review:task-review-1"));
    assert_eq!(state.items[&issue.id].reasons["review:task-review-1"].revision, 2);

    store.snooze_inbox(BOARD, &observer, &issue.id, u64::MAX, None).await?;
    assert_eq!(
        store
            .read_inbox(BOARD, &observer, InboxReadOptions::default(), 0)
            .await?
            .unread_count,
        0
    );
    store.snooze_inbox(BOARD, &observer, &issue.id, 0, None).await?;
    store
        .set_inbox_reminder(BOARD, &observer, &issue.id, "reminder-1", 1)
        .await?;
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert!(state.items[&issue.id].reasons.contains_key("reminder:reminder-1"));
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(state.items[&issue.id].reasons["reminder:reminder-1"].revision, 3);

    store
        .retract_pending_review_request(BOARD, &recipient, &issue.id, "task-review-1", 7)
        .await?;
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert!(!state.items[&issue.id].reasons.contains_key("review:task-review-1"));
    Ok(())
}

#[tokio::test]
async fn revoked_or_deleted_sources_disappear_with_pending_reminders() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller("owner", false);
    let observer = caller("observer", false);
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Inbox".into() })
        .await?;
    grant(&store, &owner, "observer", observer.access.principal.clone()).await?;
    let issue = create_issue(&store, &owner).await?;
    comment(&store, &owner, &issue.id, "one", "@observer private").await?;
    store.sync_inbox(BOARD, &observer).await?;
    store
        .set_inbox_reminder(BOARD, &observer, &issue.id, "reminder-1", 1)
        .await?;
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Revoke {
                grant_id: "observer".into(),
            },
        )
        .await?;
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert!(state.items[&issue.id].reminder.is_none());
    assert_eq!(
        store
            .read_inbox(BOARD, &observer, InboxReadOptions::default(), 0)
            .await?
            .unread_count,
        0
    );
    assert!(
        store
            .read_inbox(BOARD, &observer, InboxReadOptions::default(), 0)
            .await?
            .items
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn deleted_source_disappears_from_reads_and_counts() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller("owner", false);
    let observer = caller("observer", false);
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Inbox".into() })
        .await?;
    grant(&store, &owner, "observer", observer.access.principal.clone()).await?;
    let issue = create_issue(&store, &owner).await?;
    comment(&store, &owner, &issue.id, "one", "@observer private").await?;
    store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(
        store
            .read_inbox(BOARD, &observer, InboxReadOptions::default(), 0)
            .await?
            .unread_count,
        1
    );
    store.delete_issue(BOARD, &owner, &issue.id, issue.revision).await?;
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert!(state.items[&issue.id].unread);
    let view = store
        .read_inbox(BOARD, &observer, InboxReadOptions::default(), 0)
        .await?;
    assert_eq!(view.unread_count, 0);
    assert!(view.items.is_empty());
    Ok(())
}
