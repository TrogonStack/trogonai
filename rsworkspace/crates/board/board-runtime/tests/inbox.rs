#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::{
    board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal},
    inbox::InboxOwner,
    issue::{IssueChange, IssueStatus, NewIssue},
    task::{TaskCommand, TaskExt, TaskStatusCase},
    thread::{Content, ThreadAction, ThreadCommand},
};
use board_runtime::{
    InboxSyncPause, Store,
    access::Caller,
    feed::{EventFilter, Feed, FeedPayload},
    inbox::{InboxReadOptions, PendingReviewRequest},
};
use std::time::Duration;

const BOARD: &str = "brd_01jd0000000000000000000000";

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

fn permission_request(epoch: u64, tool_call: &str, now: u64) -> TaskCommand {
    permission_instance(epoch, "session-inbox", tool_call, tool_call, now)
}

fn permission_instance(epoch: u64, session: &str, tool_call: &str, request_id: &str, now: u64) -> TaskCommand {
    TaskCommand::RequestPermission {
        epoch,
        request_id: request_id.into(),
        expires_at_ms: now + 60_000,
        session: session.into(),
        tool_call: tool_call.into(),
        operation: None,
        options: vec![trogonai_board_threads_proto::threads::v1::TaskPermissionOption {
            option_id: "allow".into(),
            label: "Allow once".into(),
            kind: "allow_once".into(),
        }],
    }
}

async fn pending_permission(
    store: &Store,
    owner: &Caller,
    observer: &Caller,
) -> anyhow::Result<(ThreadCommand, u64, u64)> {
    store
        .mutate_board(
            BOARD,
            owner,
            BoardAction::Create {
                name: "Permissions".into(),
            },
        )
        .await?;
    store
        .mutate_board(
            BOARD,
            owner,
            BoardAction::Grant(Grant {
                id: "observer".into(),
                pattern: "*".to_owned().try_into()?,
                grantee: Grantee::Individual(observer.access.principal.clone()),
                permissions: [Permission::Read, Permission::Post, Permission::Manage].into(),
            }),
        )
        .await?;

    let thread = format!("thr_{}", ulid::Ulid::generate().to_string().to_lowercase());
    let create = ThreadCommand {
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
    let claim = ThreadCommand {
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
        ("permission-request", permission_request(epoch, "call-inbox", now)),
    ] {
        store
            .thread(
                BOARD,
                &ThreadCommand {
                    idempotency_key: Some(key.into()),
                    action: ThreadAction::Task {
                        command,
                        now_ms: now + 10,
                    },
                    ..claim.clone()
                },
            )
            .await?;
    }
    Ok((claim, epoch, now))
}

#[tokio::test]
async fn supervision_rollout_requires_writer_opt_in_and_keeps_readers_compatible() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let reader = Store::open(broker.jetstream().await).await?;
    let writer = reader.clone().with_supervision_writes(true);
    let owner = caller("owner", false);
    let observer = caller("observer", false);
    let (claim, epoch, now) = pending_permission(&writer, &owner, &observer).await?;
    let thread = &claim.thread_id;
    let report = ThreadCommand {
        idempotency_key: None,
        action: ThreadAction::Task {
            command: TaskCommand::RecordLiveRun {
                epoch,
                session: "session-inbox".into(),
                live_run: trogonai_board_threads_proto::threads::v1::TaskLiveRun {
                    checkout: Some("/workspace".into()),
                    agent: Some("worker".into()),
                    liveness: Some("running".into()),
                    ..Default::default()
                },
            },
            now_ms: now + 30,
        },
        ..claim.clone()
    };
    for command in [
        &report,
        &ThreadCommand {
            action: ThreadAction::Task {
                command: permission_request(epoch, "other", now),
                now_ms: now + 30,
            },
            idempotency_key: None,
            ..claim.clone()
        },
    ] {
        let result = reader.thread(BOARD, command).await;
        assert!(result.is_err_and(|error| error.is::<board_runtime::SupervisionWritesDisabledError>()));
    }
    writer.thread(BOARD, &report).await?;
    assert!(
        reader
            .thread_state(BOARD, thread)
            .await?
            .task()
            .unwrap()
            .live_run()
            .is_some()
    );
    assert!(reader.sync_inbox(BOARD, &observer).await?.items().contains_key(thread));
    Ok(())
}

#[tokio::test]
async fn supervision_only_the_holding_workload_can_abandon_and_never_approve() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let owner = caller("owner", false);
    let (claim, epoch, now) = pending_permission(&store, &owner, &caller("observer", false)).await?;
    let agent = caller("agent", true);
    let other = caller("other", true);
    grant(&store, &owner, "agent", agent.access.principal.clone()).await?;
    grant(&store, &owner, "other", other.access.principal.clone()).await?;
    let answer = |cancelled: bool, epoch| ThreadAction::Task {
        command: TaskCommand::AnswerPermission {
            request_id: "call-inbox".into(),
            epoch,
            session: "session-inbox".into(),
            tool_call: "call-inbox".into(),
            option_id: if cancelled { String::new() } else { "allow".into() },
            cancelled,
        },
        now_ms: now,
    };
    let id = &claim.thread_id;
    for (actor, command) in [
        (&agent, answer(false, epoch)),
        (&other, answer(true, epoch)),
        (&agent, answer(true, epoch + 1)),
    ] {
        assert!(store.write_message(BOARD, actor, id, None, command).await.is_err());
    }
    let cancelled = store.write_message(BOARD, &agent, id, None, answer(true, epoch)).await;
    assert!(
        cancelled.is_ok(),
        "the lease holder can abandon its own call: {:?}",
        cancelled.err()
    );
    let state = store.thread_state(BOARD, id).await?;
    let stored = state.task().unwrap().permission().unwrap();
    assert_eq!(stored.response_cancelled, Some(true));
    assert_eq!(stored.response_option_id.as_deref(), Some(""));
    assert!(
        store
            .write_message(BOARD, &agent, id, None, answer(true, epoch))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn permission_requests_become_authorized_inbox_attention_and_retract_after_answer() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let owner = caller("owner", false);
    let observer = caller("observer", false);
    let (claim, epoch, now) = pending_permission(&store, &owner, &observer).await?;
    let thread = claim.thread_id;
    let attention = store.sync_inbox(BOARD, &observer).await?;
    let item = attention.items().get(&thread).expect("permission inbox item");
    assert_eq!(attention.unread_count_at(0), 1);
    assert!(
        item.reasons
            .values()
            .any(|reason| { reason.source_id.starts_with("permission:") && reason.preview.contains("Allow once") })
    );

    let view = store
        .read_inbox(BOARD, &observer, InboxReadOptions::default(), now)
        .await?;
    assert_eq!(view.unread_count, 1);
    assert!(view.items[0].preview.contains("Allow once"));
    assert_eq!(
        view.items[0].link,
        format!("/boards/{BOARD}/channels?view=tasks&thread={thread}")
    );
    let mut reader = observer.clone();
    reader.access.role_cap = [Permission::Read].into();
    let restricted = store
        .read_inbox(BOARD, &reader, InboxReadOptions::default(), now)
        .await?;
    assert!(
        restricted.items.is_empty(),
        "review access must be checked on every read"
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
                        request_id: "call-inbox".into(),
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
    let answered = store
        .read_inbox(BOARD, &observer, InboxReadOptions::default(), now + 20)
        .await?;
    assert!(
        answered.items.is_empty(),
        "settled requests disappear even before another scan"
    );
    let settled = store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(settled.unread_count_at(0), 0);
    assert!(
        settled.items()[&thread]
            .reasons
            .values()
            .all(|reason| !reason.source_id.starts_with("permission:"))
    );
    Ok(())
}

#[tokio::test]
async fn permission_rights_restricted_sync_preserves_another_sessions_live_request() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let reviewer = caller("observer", false);
    let (claim, _, now) = pending_permission(&store, &caller("owner", false), &reviewer).await?;
    let thread = &claim.thread_id;
    let initial = store.sync_inbox(BOARD, &reviewer).await?;
    assert_eq!(initial.unread_count_at(now), 1);

    let mut restricted = reviewer.clone();
    restricted.access.role_cap = [Permission::Read].into();
    store.sync_inbox(BOARD, &restricted).await?;
    let hidden = store
        .read_inbox(BOARD, &restricted, InboxReadOptions::default(), now)
        .await?;
    assert!(hidden.items.is_empty());
    restricted.access.role_cap.clear();
    store.sync_inbox(BOARD, &restricted).await?;
    let preserved = store.inbox_state(BOARD, &inbox_owner(&reviewer)).await?;
    assert_eq!(preserved.items()[thread], initial.items()[thread]);
    let visible = store
        .read_inbox(BOARD, &reviewer, InboxReadOptions::default(), now)
        .await?;
    assert_eq!(visible.unread_count, 1);
    Ok(())
}

#[tokio::test]
async fn permission_rights_gained_after_scan_recover_only_unseen_requests() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let reviewer = caller("observer", false);
    let (claim, epoch, now) = pending_permission(&store, &caller("owner", false), &reviewer).await?;
    let thread = &claim.thread_id;
    let mut restricted = reviewer.clone();
    restricted.access.delegated_cap = Some([Permission::Read].into());
    let missed = store.sync_inbox(BOARD, &restricted).await?;
    assert!(missed.cursor().is_some());
    assert_eq!(missed.unread_count_at(now), 0);

    let found = store.sync_inbox(BOARD, &reviewer).await?;
    assert_eq!(found.cursor(), missed.cursor());
    assert_eq!(
        found.unread_count_at(now),
        1,
        "the feed cursor has passed the open request"
    );
    let item = &found.items()[thread];
    assert_eq!(item.reasons.len(), 1);
    assert!(
        item.reasons
            .values()
            .any(|reason| reason.preview.contains("Allow once"))
    );
    store
        .acknowledge_inbox(BOARD, &reviewer, thread, Some(item.revision), None)
        .await?;
    let update = |command| ThreadCommand {
        idempotency_key: None,
        action: ThreadAction::Task {
            command,
            now_ms: now + 30,
        },
        ..claim.clone()
    };
    store
        .thread(
            BOARD,
            &update(TaskCommand::Renew {
                epoch,
                lease_ms: 60_000,
            }),
        )
        .await?;
    let acknowledged = store.sync_inbox(BOARD, &reviewer).await?;
    assert_eq!(acknowledged.unread_count_at(now), 0);
    assert_eq!(acknowledged.items()[thread].revision, item.revision);

    store
        .thread(
            BOARD,
            &update(TaskCommand::ClearPermission {
                request_id: "call-inbox".into(),
                epoch,
                session: "session-inbox".into(),
                tool_call: "call-inbox".into(),
            }),
        )
        .await?;
    store
        .thread(BOARD, &update(permission_request(epoch, "next-call", now)))
        .await?;
    let next = store.sync_inbox(BOARD, &reviewer).await?;
    assert_eq!(next.unread_count_at(now), 1);
    store
        .dismiss_inbox(BOARD, &reviewer, thread, Some(next.items()[thread].revision), None)
        .await?;
    store.sync_inbox(BOARD, &restricted).await?;
    let dismissed = store.sync_inbox(BOARD, &reviewer).await?;
    assert!(dismissed.items()[thread].dismissed);
    assert_eq!(dismissed.unread_count_at(now), 0);
    Ok(())
}

#[tokio::test]
async fn permission_delivery_posting_without_manage_cannot_answer() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let reviewer = caller("observer", false);
    let (claim, epoch, now) = pending_permission(&store, &caller("owner", false), &reviewer).await?;
    let thread = &claim.thread_id;
    let mut writer = reviewer.clone();
    writer.access.delegated_cap = Some([Permission::Read, Permission::Post].into());
    assert_eq!(store.sync_inbox(BOARD, &writer).await?.unread_count_at(now), 0);
    let answer = |cancelled: bool| ThreadAction::Task {
        command: TaskCommand::AnswerPermission {
            request_id: "call-inbox".into(),
            epoch,
            session: "session-inbox".into(),
            tool_call: "call-inbox".into(),
            option_id: if cancelled { String::new() } else { "allow".into() },
            cancelled,
        },
        now_ms: now,
    };
    for cancelled in [false, true] {
        let result = store
            .write_message(BOARD, &writer, thread, None, answer(cancelled))
            .await;
        assert!(result.is_err_and(|error| error.is::<board_runtime::access::AccessError>()));
    }
    assert_eq!(store.sync_inbox(BOARD, &reviewer).await?.unread_count_at(now), 1);
    store
        .write_message(BOARD, &reviewer, thread, None, answer(false))
        .await?;
    Ok(())
}

#[tokio::test]
async fn permission_delivery_reused_and_delimited_calls_are_distinct_after_acknowledgement() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let reviewer = caller("observer", false);
    let (claim, epoch, now) = pending_permission(&store, &caller("owner", false), &reviewer).await?;
    let thread = &claim.thread_id;
    let mut restricted = reviewer.clone();
    restricted.access.role_cap = [Permission::Read].into();
    let update = |command| ThreadCommand {
        idempotency_key: None,
        action: ThreadAction::Task {
            command,
            now_ms: now + 30,
        },
        ..claim.clone()
    };
    let first = store.sync_inbox(BOARD, &reviewer).await?;
    let mut revision = first.items()[thread].revision;
    let mut previous = ("session-inbox", "call-inbox", "call-inbox");
    for (session, call, request) in [
        ("session-inbox", "call-inbox", "reused"),
        ("a:b", "c", "delimited:one"),
        ("a", "b:c", "delimited:two"),
    ] {
        store
            .acknowledge_inbox(BOARD, &reviewer, thread, Some(revision), None)
            .await?;
        store
            .thread(
                BOARD,
                &update(TaskCommand::ClearPermission {
                    epoch,
                    request_id: previous.2.into(),
                    session: previous.0.into(),
                    tool_call: previous.1.into(),
                }),
            )
            .await?;
        if session != previous.0 {
            store
                .thread(
                    BOARD,
                    &update(TaskCommand::RecordSession {
                        epoch,
                        session: session.into(),
                    }),
                )
                .await?;
        }
        store
            .thread(BOARD, &update(permission_instance(epoch, session, call, request, now)))
            .await?;
        if session != previous.0 {
            // The full reviewer must rediscover this call after the shared cursor advanced.
            assert_eq!(store.sync_inbox(BOARD, &restricted).await?.unread_count_at(now), 0);
        }
        let next = store.sync_inbox(BOARD, &reviewer).await?;
        assert_eq!(next.unread_count_at(now), 1, "missing request {request}");
        let item = &next.items()[thread];
        assert_eq!(item.reasons.len(), 1);
        assert!(item.revision > revision);
        revision = item.revision;
        previous = (session, call, request);
    }
    Ok(())
}

#[tokio::test]
async fn permission_delivery_projection_outage_does_not_block_mentions_or_erase_reviews() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let owner = caller("owner", false);
    let reviewer = caller("observer", false);
    let (claim, epoch, now) = pending_permission(&store, &owner, &reviewer).await?;
    let thread = &claim.thread_id;
    let initial = store.sync_inbox(BOARD, &reviewer).await?;
    assert_eq!(initial.unread_count_at(now), 1);
    let issue = create_issue(&store, &owner).await?;
    comment(
        &store,
        &owner,
        &issue.thread_id,
        "during-outage",
        "@observer independent",
    )
    .await?;
    let mut outage = store.clone();
    outage.fail_inbox_permission_reads();
    let during = outage.sync_inbox(BOARD, &reviewer).await?;
    assert_eq!(during.items()[thread], initial.items()[thread]);
    assert!(during.items()[&issue.id].reasons.contains_key("mention"));
    store
        .thread(
            BOARD,
            &ThreadCommand {
                idempotency_key: None,
                action: ThreadAction::Task {
                    command: TaskCommand::Release { epoch },
                    now_ms: now + 30,
                },
                ..claim.clone()
            },
        )
        .await?;
    let deferred = outage.sync_inbox(BOARD, &reviewer).await?;
    assert_eq!(deferred.items()[thread], initial.items()[thread]);
    let visible = outage
        .read_inbox(BOARD, &reviewer, InboxReadOptions::default(), now)
        .await?;
    assert_eq!(visible.unread_count, 1);
    assert_eq!(visible.items[0].issue_id, issue.id);
    let recovered = store.sync_inbox(BOARD, &reviewer).await?;
    assert!(recovered.items()[thread].reasons.is_empty());
    assert!(recovered.items()[&issue.id].reasons.contains_key("mention"));
    Ok(())
}

#[tokio::test]
async fn permission_clear_survives_concurrent_lease_and_live_run_updates() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let observer = caller("observer", false);
    let (claim, epoch, now) = pending_permission(&store, &caller("owner", false), &observer).await?;
    let thread = &claim.thread_id;
    assert!(store.sync_inbox(BOARD, &observer).await?.items().contains_key(thread));
    let change = |command| ThreadCommand {
        idempotency_key: None,
        action: ThreadAction::Task {
            command,
            now_ms: now + 20,
        },
        ..claim.clone()
    };
    let report = change(TaskCommand::RecordLiveRun {
        epoch,
        session: "session-inbox".into(),
        live_run: trogonai_board_threads_proto::threads::v1::TaskLiveRun {
            checkout: Some("/workspace".into()),
            agent: Some("worker".into()),
            liveness: Some("running".into()),
            ..Default::default()
        },
    });
    let renew = change(TaskCommand::Renew {
        epoch,
        lease_ms: 60_000,
    });
    let clear = change(TaskCommand::ClearPermission {
        request_id: "call-inbox".into(),
        epoch,
        session: "session-inbox".into(),
        tool_call: "call-inbox".into(),
    });
    let results = tokio::join!(
        store.thread(BOARD, &report),
        store.thread(BOARD, &renew),
        store.thread(BOARD, &clear)
    );
    for result in [results.0, results.1, results.2] {
        assert!(result.is_ok(), "a concurrent update lost its write: {:?}", result.err());
    }
    let state = store.thread_state(BOARD, thread).await?;
    let task = state.task().unwrap();
    assert!(task.live_run().is_some());
    assert!(task.permission().is_none());
    let settled = store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(settled.unread_count_at(now + 20), 0);
    assert!(settled.items()[thread].reasons.is_empty());
    Ok(())
}

#[tokio::test]
async fn task_cancellation_survives_a_concurrent_live_report() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let reviewer = caller("observer", false);
    let (claim, epoch, now) = pending_permission(&store, &caller("owner", false), &reviewer).await?;
    let initial = store.sync_inbox(BOARD, &reviewer).await?;
    assert_eq!(initial.unread_count_at(now), 1);
    let change = |command| ThreadCommand {
        idempotency_key: None,
        action: ThreadAction::Task {
            command,
            now_ms: now + 20,
        },
        ..claim.clone()
    };
    let report = change(TaskCommand::RecordLiveRun {
        epoch,
        session: "session-inbox".into(),
        live_run: trogonai_board_threads_proto::threads::v1::TaskLiveRun {
            checkout: Some("/workspace".into()),
            agent: Some("worker".into()),
            liveness: Some("running".into()),
            ..Default::default()
        },
    });
    let cancel = change(TaskCommand::Cancel);
    // Either write may win. A report may be stale after cancellation, but
    // a concurrent report must never prevent cancellation.
    let (_, canceled) = tokio::join!(biased; store.thread(BOARD, &report), store.thread(BOARD, &cancel));
    canceled?;
    let state = store.thread_state(BOARD, &claim.thread_id).await?;
    let task = state.task().unwrap();
    assert!(matches!(task.status().case(), Some(TaskStatusCase::Canceled(_))));
    assert!(task.live_run().is_none());
    assert!(task.permission().is_none());
    assert_eq!(store.sync_inbox(BOARD, &reviewer).await?.unread_count_at(now + 20), 0);
    Ok(())
}

#[tokio::test]
async fn permission_reconciliation_preserves_replacements_and_unrelated_attention() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let owner = caller("owner", false);
    let observer = caller("observer", false);
    let (claim, epoch, now) = pending_permission(&store, &owner, &observer).await?;
    let thread = &claim.thread_id;
    let initial = store.sync_inbox(BOARD, &observer).await?;
    let item = &initial.items()[thread];
    let original = &item.reasons.values().next().unwrap().source_id;
    let original_revision = item.review_revisions[original];
    let transition = |key: &str, command| ThreadCommand {
        idempotency_key: Some(key.into()),
        action: ThreadAction::Task {
            command,
            now_ms: now + 20,
        },
        ..claim.clone()
    };
    let clear = transition(
        "clear-first",
        TaskCommand::ClearPermission {
            request_id: "call-inbox".into(),
            epoch,
            session: "session-inbox".into(),
            tool_call: "call-inbox".into(),
        },
    );
    store.thread(BOARD, &clear).await?;
    let pause = std::sync::Arc::new(InboxSyncPause::new());
    let mut stale_store = store.clone();
    stale_store.pause_next_inbox_advance(pause.clone());
    let stale_observer = observer.clone();
    let stale = tokio::spawn(async move { stale_store.sync_inbox(BOARD, &stale_observer).await });
    tokio::time::timeout(Duration::from_secs(15), pause.arrived()).await?;

    let next = transition("request-next", permission_request(epoch, "call-next", now));
    store.thread(BOARD, &next).await?;
    comment(&store, &owner, thread, "related", "@observer still relevant").await?;
    let latest = store.sync_inbox(BOARD, &observer).await?;
    pause.release();
    let resumed = tokio::time::timeout(Duration::from_secs(15), stale).await???;
    assert_eq!(resumed, latest);
    let item = &resumed.items()[thread];
    assert_eq!(item.review_revisions[original], original_revision);
    assert_eq!(item.reasons.len(), 2);
    assert!(
        item.reasons
            .values()
            .any(|reason| reason.source_id.starts_with("permission:") && &reason.source_id != original)
    );
    store
        .thread(BOARD, &transition("release-next", TaskCommand::Release { epoch }))
        .await?;
    let released = store.sync_inbox(BOARD, &observer).await?;
    let remaining = &released.items()[thread].reasons;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining.values().next().unwrap().preview, "@observer still relevant");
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
    store.set_subscription(BOARD, &observer, &issue.thread_id, true).await?;
    let first = comment(
        &store,
        &owner,
        &issue.thread_id,
        "one",
        "Please review @observer and @agent",
    )
    .await?;

    let observer_view = store.sync_inbox(BOARD, &observer).await?;
    let item = &observer_view.items()[&issue.id];
    assert_eq!(item.revision, 1);
    assert_eq!(item.reasons.len(), 2);
    assert!(item.reasons.contains_key("mention"));
    assert!(item.reasons.contains_key("subscription"));
    assert_eq!(observer_view.unread_count_at(0), 1);

    let agent_view = store.sync_inbox(BOARD, &agent).await?;
    assert_eq!(agent_view.unread_count_at(0), 1);
    assert_eq!(agent_view.items()[&issue.id].reasons.len(), 1);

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
        agent_after.items()[&issue.id].reasons["mention"].comment_id.as_deref(),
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
    store.set_subscription(BOARD, &observer, &issue.thread_id, true).await?;
    let mut comments = Vec::new();
    for index in 1..=9 {
        let text = if index == 9 {
            "ordinary update".to_owned()
        } else {
            format!("@observer update {index}")
        };
        comments.push(comment(&store, &owner, &issue.thread_id, &format!("comment-{index}"), &text).await?);
    }
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(state.items()[&issue.id].revision, 9);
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
    assert_eq!(
        view.items[0].link,
        format!("/boards/{BOARD}/issues/{}?comment={}", issue.id, comments[8])
    );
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
    assert!(state.items()[&issue.id].reasons.contains_key("assignment"));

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
    assert!(state.items()[&issue.id].reasons.contains_key("review:task-review-1"));
    assert_eq!(state.items()[&issue.id].reasons["review:task-review-1"].revision, 2);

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
    assert!(state.items()[&issue.id].reasons.contains_key("reminder:reminder-1"));
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(state.items()[&issue.id].reasons["reminder:reminder-1"].revision, 3);

    store
        .retract_pending_review_request(BOARD, &recipient, &issue.id, "task-review-1", 7)
        .await?;
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert!(!state.items()[&issue.id].reasons.contains_key("review:task-review-1"));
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
    comment(&store, &owner, &issue.thread_id, "one", "@observer private").await?;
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
    assert!(state.items()[&issue.id].reminder.is_none());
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
    comment(&store, &owner, &issue.thread_id, "one", "@observer private").await?;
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
    assert!(state.items()[&issue.id].unread);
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
    store.set_subscription(BOARD, &observer, &issue.thread_id, true).await?;
    store.sync_inbox(BOARD, &observer).await?;
    comment(&store, &owner, &issue.thread_id, "first", "@observer first").await?;

    let pause = std::sync::Arc::new(InboxSyncPause::new());
    let mut stale_store = store.clone();
    stale_store.pause_next_inbox_advance(pause.clone());
    let stale_observer = observer.clone();
    let stale = tokio::spawn(async move { stale_store.sync_inbox(BOARD, &stale_observer).await });
    tokio::time::timeout(Duration::from_secs(15), pause.arrived()).await?;

    let newest = comment(&store, &owner, &issue.thread_id, "second", "@observer second").await?;
    let advanced = store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(
        advanced.items()[&issue.id].reasons["subscription"]
            .comment_id
            .as_deref(),
        Some(newest.as_str())
    );

    pause.release();
    let stale = tokio::time::timeout(Duration::from_secs(15), stale).await???;
    assert_eq!(stale.cursor(), advanced.cursor());
    assert_eq!(stale.items()[&issue.id].revision, 2);
    assert_eq!(
        stale.items()[&issue.id].reasons["subscription"].comment_id.as_deref(),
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
    store.set_subscription(BOARD, &observer, &issue.thread_id, true).await?;
    let before = store.sync_inbox(BOARD, &observer).await?.into_cursor();
    let message = comment(&store, &owner, &issue.thread_id, "retry", "@observer retry this").await?;

    let mut source_outage = store.clone();
    source_outage.fail_inbox_source_reads();
    let error = source_outage.sync_inbox(BOARD, &observer).await.unwrap_err();
    assert!(format!("{error:#}").contains("simulated inbox source read failure"));
    let recipient = inbox_owner(&observer);
    let after_source_error = store.inbox_state(BOARD, &recipient).await?;
    assert_eq!(after_source_error.cursor(), before.as_deref());
    assert!(after_source_error.items().get(&issue.id).is_none_or(|item| {
        !item
            .reasons
            .values()
            .any(|reason| reason.comment_id.as_deref() == Some(message.as_str()))
    }));

    let mut subscription_outage = store.clone();
    subscription_outage.fail_inbox_subscription_reads();
    let error = subscription_outage.sync_inbox(BOARD, &observer).await.unwrap_err();
    assert!(format!("{error:#}").contains("simulated inbox subscription read failure"));
    assert_eq!(store.inbox_state(BOARD, &recipient).await?.cursor(), before.as_deref());

    let recovered = store.sync_inbox(BOARD, &observer).await?;
    assert_ne!(recovered.cursor(), before.as_deref());
    assert!(
        recovered.items()[&issue.id]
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
    comment(&store, &owner, &issue.thread_id, "one", "@observer private").await?;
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
    let reminder = during_outage.items()[&issue.id].reminder.as_ref().unwrap();
    assert_eq!(reminder.id, "reminder-1");
    assert!(!reminder.surfaced);
    assert!(
        !during_outage.items()[&issue.id]
            .reasons
            .contains_key("reminder:reminder-1")
    );

    let recovered = store.sync_inbox(BOARD, &observer).await?;
    assert!(recovered.items()[&issue.id].reasons.contains_key("reminder:reminder-1"));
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
    store.set_subscription(BOARD, &observer, &issue.thread_id, true).await?;
    let message = comment(&store, &owner, &issue.thread_id, "recorded", "@observer timestamp").await?;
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
    let reason = state.items()[&issue.id]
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
    store.set_subscription(BOARD, &observer, &older.thread_id, true).await?;
    for index in 0..5 {
        comment(
            &store,
            &owner,
            &older.thread_id,
            &format!("older-{index}"),
            &format!("@observer older {index}"),
        )
        .await?;
    }
    assert_eq!(store.sync_inbox(BOARD, &observer).await?.items()[&older.id].revision, 5);

    tokio::time::sleep(Duration::from_millis(30)).await;
    let recent = create_issue(&store, &owner).await?;
    store
        .set_subscription(BOARD, &observer, &recent.thread_id, true)
        .await?;
    let recent_comment = comment(&store, &owner, &recent.thread_id, "recent", "@observer recent").await?;
    let state = store.sync_inbox(BOARD, &observer).await?;
    assert_eq!(state.items()[&recent.id].revision, 1);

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
    store.set_subscription(BOARD, &observer, &issue.thread_id, true).await?;
    let mut comments = Vec::new();
    for index in 0..6 {
        comments.push(
            comment(
                &store,
                &owner,
                &issue.thread_id,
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
    assert_eq!(
        view.items[0].link,
        format!(
            "/boards/{BOARD}/issues/{}?comment={}",
            issue.id,
            comments.last().unwrap()
        )
    );
    Ok(())
}

#[tokio::test]
async fn permission_delivery_live_run_details_require_opt_in_before_persistence() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let (claim, epoch, now) = pending_permission(&store, &caller("owner", false), &caller("observer", false)).await?;
    let report = ThreadCommand {
        idempotency_key: None,
        action: ThreadAction::Task {
            command: TaskCommand::RecordLiveRun {
                epoch,
                session: "session-inbox".into(),
                live_run: trogonai_board_threads_proto::threads::v1::TaskLiveRun {
                    checkout: Some("/workspace".into()),
                    agent: Some("worker".into()),
                    liveness: Some("running".into()),
                    machine: Some("machine".into()),
                    terminal: Some("terminal".into()),
                    diff: Some("change".into()),
                    result: Some("result".into()),
                },
            },
            now_ms: now + 20,
        },
        ..claim
    };
    let written = store.thread(BOARD, &report).await?;
    let detailed = store.clone().with_live_run_details(true);
    let state = detailed.thread_state(BOARD, &report.thread_id).await?;
    let run = state.task().unwrap().live_run().unwrap();
    let transition = written.events().as_slice()[0].change().unwrap().task_event().unwrap();
    let Some(board_domain::task::TaskEventCase::LiveRunRecorded(recorded)) = transition.case() else {
        panic!("expected a live run report");
    };
    assert_eq!(recorded.live_run.as_option(), Some(run));
    assert_eq!(run.agent.as_deref(), Some("worker"));
    assert_eq!(run.liveness.as_deref(), Some("running"));
    assert!(
        run.machine.is_none()
            && run.checkout.is_none()
            && run.terminal.is_none()
            && run.diff.is_none()
            && run.result.is_none()
    );
    detailed.thread(BOARD, &report).await?;
    let state = store.thread_state(BOARD, &report.thread_id).await?;
    assert_eq!(
        state.task().unwrap().live_run().unwrap().checkout.as_deref(),
        Some("/workspace")
    );
    Ok(())
}

#[tokio::test]
async fn live_run_receipt_survives_details_policy_changes() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await)
        .await?
        .with_supervision_writes(true);
    let owner = caller("owner", false);
    let agent = caller("agent", true);
    let (claim, epoch, now) = pending_permission(&store, &owner, &caller("observer", false)).await?;
    grant(&store, &owner, "agent", agent.access.principal.clone()).await?;
    let thread = &claim.thread_id;
    let report = |checkout: &str| ThreadAction::Task {
        command: TaskCommand::RecordLiveRun {
            epoch,
            session: "session-inbox".into(),
            live_run: trogonai_board_threads_proto::threads::v1::TaskLiveRun {
                checkout: Some(checkout.into()),
                agent: Some("worker".into()),
                liveness: Some("running".into()),
                ..Default::default()
            },
        },
        now_ms: now + 20,
    };
    let detailed = store.clone().with_live_run_details(true);
    for (writer, retry, key, expected) in [
        (&store, &detailed, "minimal", None),
        (&detailed, &store, "detailed", Some("/workspace")),
    ] {
        let original = writer
            .write_message(BOARD, &agent, thread, Some(key.into()), report("/workspace"))
            .await?;
        let replay = retry
            .write_message(BOARD, &agent, thread, Some(key.into()), report("/workspace"))
            .await;
        assert!(replay.is_ok(), "lost {key} receipt after policy change: {replay:?}");
        assert_eq!(replay?.cursor, original.cursor);
        let state = store.thread_state(BOARD, thread).await?;
        assert_eq!(state.task().unwrap().live_run().unwrap().checkout.as_deref(), expected);
        assert!(
            retry
                .write_message(BOARD, &agent, thread, Some(key.into()), report("/different"))
                .await
                .is_err_and(|error| matches!(
                    error.downcast_ref(),
                    Some(board_domain::thread::ThreadError::KeyConflict)
                ))
        );
    }
    Ok(())
}
