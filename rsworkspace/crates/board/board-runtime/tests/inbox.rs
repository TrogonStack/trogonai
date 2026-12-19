#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::{
    board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal},
    inbox::InboxOwner,
    issue::{IssueChange, IssueStatus, NewIssue},
    task::TaskCommand,
    thread::{Content, ThreadAction},
};
use board_runtime::{
    InboxSyncPause, Store,
    access::Caller,
    feed::{EventFilter, Feed, FeedPayload},
    inbox::{InboxReadOptions, PendingReviewRequest},
};
use std::time::Duration;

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

fn inbox_owner(caller: &Caller) -> InboxOwner {
    InboxOwner {
        principal: caller.access.principal.clone(),
        profile: caller.profile.clone(),
        actor: caller.actor(),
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
async fn permission_requests_become_authorized_inbox_attention_and_retract_after_answer() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller("owner", false);
    let observer = caller("observer", false);
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Create {
                name: "Permissions".into(),
            },
        )
        .await?;
    grant(&store, &owner, "observer", observer.access.principal.clone()).await?;

    let thread = format!("thr-{}", ulid::Ulid::generate().to_string().to_lowercase());
    let create = board_domain::thread::ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: thread.clone(),
        actor: owner.actor(),
        idempotency_key: Some("permission-create".into()),
        action: ThreadAction::CreateTask {
            assignee: None,
            channel: "eng".into(),
            content: Content {
                markdown: "Permission attention".into(),
                ..Default::default()
            },
            labels: Default::default(),
            needs: Default::default(),
        },
    };
    store.thread(BOARD, &create).await?;

    let now = board_runtime::inbox::now_ms()?;
    let claim = board_domain::thread::ThreadCommand {
        actor_profile: None,
        actor_is_workload: true,
        can_write_locked: true,
        thread_id: thread.clone(),
        actor: "agent".into(),
        idempotency_key: Some("permission-claim".into()),
        action: ThreadAction::Task {
            command: TaskCommand::Claim { lease_ms: 60_000 },
            now_ms: now,
        },
    };
    store.thread(BOARD, &claim).await?;
    let epoch = store
        .thread_state(BOARD, &thread)
        .await?
        .task()
        .map(|task| task.attempts())
        .unwrap();
    for (key, command) in [
        (
            "permission-session",
            TaskCommand::RecordSession {
                epoch,
                session: "session-inbox".into(),
            },
        ),
        (
            "permission-request",
            TaskCommand::RequestPermission {
                epoch,
                session: "session-inbox".into(),
                tool_call: "call-inbox".into(),
                options: vec![trogonai_proto::board::threads::v1::TaskPermissionOption {
                    option_id: "allow".into(),
                    label: "Allow once".into(),
                    kind: "allow_once".into(),
                }],
            },
        ),
    ] {
        store
            .thread(
                BOARD,
                &board_domain::thread::ThreadCommand {
                    actor_profile: None,
                    actor_is_workload: true,
                    can_write_locked: true,
                    thread_id: thread.clone(),
                    actor: "agent".into(),
                    idempotency_key: Some(key.into()),
                    action: ThreadAction::Task {
                        command,
                        now_ms: now + 10,
                    },
                },
            )
            .await?;
    }

    let attention = store.sync_inbox(BOARD, &observer).await?;
    let item = attention.items.get(&thread).expect("permission inbox item");
    assert_eq!(attention.unread_count_at(0), 1);
    assert!(
        item.reasons
            .values()
            .any(|reason| { reason.source_id.starts_with("permission:") && reason.preview.contains("Allow once") })
    );

    store
        .thread(
            BOARD,
            &board_domain::thread::ThreadCommand {
                actor_profile: None,
                actor_is_workload: false,
                can_write_locked: true,
                thread_id: thread.clone(),
                actor: observer.actor(),
                idempotency_key: Some("permission-answer".into()),
                action: ThreadAction::Task {
                    command: TaskCommand::AnswerPermission {
                        epoch,
                        session: "session-inbox".into(),
                        tool_call: "call-inbox".into(),
                        option_id: "allow".into(),
                        cancelled: false,
                    },
                    now_ms: now + 20,
                },
            },
        )
        .await?;
    let settled = store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(settled.unread_count_at(0), 0);
    assert!(
        settled.items[&thread]
            .reasons
            .values()
            .all(|reason| !reason.source_id.starts_with("permission:"))
    );
    Ok(())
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

#[tokio::test]
async fn concurrent_readers_keep_the_same_scan_and_attention() -> anyhow::Result<()> {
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
    store.sync_inbox(BOARD, &observer).await?;
    comment(&store, &owner, &issue.id, "first", "@observer first").await?;

    let pause = std::sync::Arc::new(InboxSyncPause::new());
    let mut stale_store = store.clone();
    stale_store.pause_next_inbox_advance(pause.clone());
    let stale_observer = observer.clone();
    let stale = tokio::spawn(async move { stale_store.sync_inbox(BOARD, &stale_observer).await });
    tokio::time::timeout(Duration::from_secs(15), pause.arrived()).await?;

    let newest = comment(&store, &owner, &issue.id, "second", "@observer second").await?;
    let advanced = store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(
        advanced.items[&issue.id].reasons["subscription"].comment_id.as_deref(),
        Some(newest.as_str())
    );

    pause.release();
    let stale = tokio::time::timeout(Duration::from_secs(15), stale).await???;
    assert_eq!(stale.cursor, advanced.cursor);
    assert_eq!(stale.items[&issue.id].revision, 2);
    assert_eq!(
        stale.items[&issue.id].reasons["subscription"].comment_id.as_deref(),
        Some(newest.as_str())
    );
    Ok(())
}

#[tokio::test]
async fn operational_source_and_subscription_errors_leave_scan_retryable() -> anyhow::Result<()> {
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
    let before = store.sync_inbox(BOARD, &observer).await?.cursor;
    let message = comment(&store, &owner, &issue.id, "retry", "@observer retry this").await?;

    let mut source_outage = store.clone();
    source_outage.fail_inbox_source_reads();
    let error = source_outage.sync_inbox(BOARD, &observer).await.unwrap_err();
    assert!(format!("{error:#}").contains("simulated inbox source read failure"));
    let recipient = inbox_owner(&observer);
    let after_source_error = store.inbox_state(BOARD, &recipient).await?;
    assert_eq!(after_source_error.cursor, before);
    assert!(after_source_error.items.get(&issue.id).is_none_or(|item| {
        !item
            .reasons
            .values()
            .any(|reason| reason.comment_id.as_deref() == Some(message.as_str()))
    }));

    let mut subscription_outage = store.clone();
    subscription_outage.fail_inbox_subscription_reads();
    let error = subscription_outage.sync_inbox(BOARD, &observer).await.unwrap_err();
    assert!(format!("{error:#}").contains("simulated inbox subscription read failure"));
    assert_eq!(store.inbox_state(BOARD, &recipient).await?.cursor, before);

    let recovered = store.sync_inbox(BOARD, &observer).await?;
    assert_ne!(recovered.cursor, before);
    assert!(
        recovered.items[&issue.id]
            .reasons
            .values()
            .any(|reason| reason.comment_id.as_deref() == Some(message.as_str()))
    );
    Ok(())
}

#[tokio::test]
async fn operational_source_errors_do_not_suppress_due_reminders() -> anyhow::Result<()> {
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

    let mut source_outage = store.clone();
    source_outage.fail_inbox_source_reads();
    let error = source_outage.sync_inbox(BOARD, &observer).await.unwrap_err();
    assert!(format!("{error:#}").contains("simulated inbox source read failure"));
    let recipient = inbox_owner(&observer);
    let during_outage = store.inbox_state(BOARD, &recipient).await?;
    let reminder = during_outage.items[&issue.id].reminder.as_ref().unwrap();
    assert_eq!(reminder.id, "reminder-1");
    assert!(!reminder.surfaced);
    assert!(
        !during_outage.items[&issue.id]
            .reasons
            .contains_key("reminder:reminder-1")
    );

    let recovered = store.sync_inbox(BOARD, &observer).await?;
    assert!(recovered.items[&issue.id].reasons.contains_key("reminder:reminder-1"));
    Ok(())
}

#[tokio::test]
async fn feed_reasons_use_the_events_recorded_time() -> anyhow::Result<()> {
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
    let message = comment(&store, &owner, &issue.id, "recorded", "@observer timestamp").await?;
    let scanned = Feed::new(&store)
        .scan_page(BOARD, &observer.access, None, &EventFilter::default(), 100)
        .await?;
    let recorded_at_ms = scanned
        .iter()
        .find(|record| {
            record.visible.as_ref().is_some_and(|event| match &event.event {
                FeedPayload::Thread(thread) => thread
                    .message
                    .as_option()
                    .is_some_and(|candidate| candidate.id == message),
                _ => false,
            })
        })
        .map(|record| u64::try_from(record.recorded_at.timestamp_millis()).unwrap_or(0))
        .unwrap();

    tokio::time::sleep(Duration::from_millis(20)).await;
    let state = store.sync_inbox(BOARD, &observer).await?;
    let reason = state.items[&issue.id]
        .reasons
        .values()
        .find(|reason| reason.comment_id.as_deref() == Some(message.as_str()))
        .unwrap();
    assert_eq!(reason.occurred_at_ms, recorded_at_ms);
    Ok(())
}

#[tokio::test]
async fn recent_lower_revision_issue_outranks_older_high_revision_issue() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller("owner", false);
    let observer = caller("observer", false);
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Inbox".into() })
        .await?;
    grant(&store, &owner, "observer", observer.access.principal.clone()).await?;

    let older = create_issue(&store, &owner).await?;
    store.set_subscription(BOARD, &observer, &older.id, true).await?;
    for index in 0..5 {
        comment(
            &store,
            &owner,
            &older.id,
            &format!("older-{index}"),
            &format!("@observer older {index}"),
        )
        .await?;
    }
    assert_eq!(store.sync_inbox(BOARD, &observer).await?.items[&older.id].revision, 5);

    tokio::time::sleep(Duration::from_millis(30)).await;
    let recent = create_issue(&store, &owner).await?;
    store.set_subscription(BOARD, &observer, &recent.id, true).await?;
    let recent_comment = comment(&store, &owner, &recent.id, "recent", "@observer recent").await?;
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(state.items[&recent.id].revision, 1);

    let view = store
        .read_inbox(
            BOARD,
            &observer,
            InboxReadOptions {
                limit: 1,
                ..Default::default()
            },
            0,
        )
        .await?;
    assert_eq!(view.unread_count, 2);
    assert_eq!(view.items.len(), 1);
    assert_eq!(view.items[0].issue_id, recent.id);
    assert_eq!(view.items[0].comment_id.as_deref(), Some(recent_comment.as_str()));
    Ok(())
}

#[tokio::test]
async fn same_time_events_keep_the_newest_exact_comment_link() -> anyhow::Result<()> {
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
    for index in 0..6 {
        comments.push(
            comment(
                &store,
                &owner,
                &issue.id,
                &format!("same-time-{index}"),
                &format!("@observer same time {index}"),
            )
            .await?,
        );
    }

    store.sync_inbox(BOARD, &observer).await?;
    let view = store
        .read_inbox(BOARD, &observer, InboxReadOptions::default(), 0)
        .await?;
    assert_eq!(view.items[0].comment_id.as_deref(), comments.last().map(String::as_str));
    assert!(
        view.items[0]
            .link
            .contains(&format!("message={}", comments.last().unwrap()))
    );
    Ok(())
}
