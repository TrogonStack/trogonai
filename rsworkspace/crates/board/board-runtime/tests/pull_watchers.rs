#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use std::{collections::BTreeSet, sync::Arc};

use anyhow::Context;
use board_domain::board::{AccessContext, GithubIdentity, Principal};
use board_runtime::{
    Store,
    pull_watchers::{ClaimCheck, MatchSource, PullWatcherError, VercelWakeTarget},
};
use futures_util::future::join_all;
use serde_json::json;
use sha2::{Digest, Sha256};

#[tokio::test]
async fn leased_match_survives_broker_restart_and_replacement_fences_ack() -> anyhow::Result<()> {
    let board = "brd-01jd0000000000000000000000";
    let owner = Principal::Workload("owner".to_owned().try_into()?);
    let mut access = AccessContext {
        principal: owner.clone(),
        github: None,
        groups: Default::default(),
        role_cap: Default::default(),
        delegated_cap: None,
    };
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    let registration = queue
        .register(board, &access, [("review".into(), "releases".into())].into(), 10)
        .await?;
    assert_eq!(registration.owner_id(), "owner");
    assert!(registration.workflow_repository_id().is_none());
    let snapshot = queue.snapshot(board, &owner).await?;
    let matches = [11, 12]
        .into_iter()
        .map(|position| MatchSource {
            position,
            watcher: "review".into(),
            thread: "thread".into(),
        })
        .collect();
    assert!(queue.advance(&snapshot, 12, matches).await?);

    let now = 1_000;
    let snapshot = queue.snapshot(board, &owner).await?;
    let candidates = snapshot.claimable(now);
    let [head] = candidates.as_slice() else {
        anyhow::bail!("expected one claimable match in the thread");
    };
    let claim = |id: &str| {
        vec![ClaimCheck {
            id: id.into(),
            visible: true,
        }]
    };
    let first = queue
        .claim(&snapshot, now, 10, claim(&head.id))
        .await?
        .and_then(|mut matches| matches.pop())
        .context("initial lease")?;
    assert_eq!(first.source.position, 11);
    assert_eq!(first.attempt, 0);

    access.github = Some(Box::new(GithubIdentity {
        repository: "acme/watchers".into(),
        repository_id: "123456".into(),
        workflow_ref: None,
        git_ref: None,
        event: None,
    }));
    let identified = queue.register(board, &access, registration.watch.clone(), 20).await?;
    assert_eq!(identified.workflow_repository_id(), Some("123456"));
    assert_eq!(identified.hash, registration.hash);
    drop(store);

    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    let snapshot = queue.snapshot(board, &owner).await?;
    assert_eq!(snapshot.registration(), Some(&identified));
    assert_eq!(snapshot.after(), 12);
    assert_eq!(snapshot.registration_at(13), Some(&identified));
    let next = now + 5 * 60 * 1_000;
    assert!(snapshot.claimable(next - 1).is_empty());
    assert_eq!(snapshot.claimable(next)[0].id, first.id);
    let replacement = queue
        .claim(&snapshot, next, 10, claim(&first.id))
        .await?
        .and_then(|mut matches| matches.pop())
        .context("replacement lease")?;
    assert_eq!(replacement.id, first.id);
    assert_eq!(replacement.attempt, 1);
    assert_ne!(replacement.lease, first.lease);
    let stale = queue
        .ack(board, &owner, &first.id, &first.lease, false, next)
        .await
        .expect_err("old lease must be fenced");
    assert!(matches!(
        stale.downcast_ref::<PullWatcherError>(),
        Some(PullWatcherError::StaleLease)
    ));
    queue
        .ack(board, &owner, &replacement.id, &replacement.lease, false, next)
        .await?;
    let snapshot = queue.snapshot(board, &owner).await?;
    assert_eq!(snapshot.claimable(next)[0].source.position, 12);
    Ok(())
}

#[tokio::test]
async fn watcher_wake_reservation_survives_restart_and_fences_competing_dispatchers() -> anyhow::Result<()> {
    let board = "brd-01jd0000000000000000000000";
    let owner = Principal::Workload("deployment".to_owned().try_into()?);
    let access = AccessContext {
        principal: owner.clone(),
        github: None,
        groups: Default::default(),
        role_cap: Default::default(),
        delegated_cap: None,
    };
    let target = VercelWakeTarget {
        team_id: "team_fixture".into(),
        project_id: "prj_fixture".into(),
        environment: "preview".into(),
        path: "/board".into(),
        branch: Some("review".into()),
    };
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    let registration = queue
        .register_with_wake(
            board,
            &access,
            [("review".into(), "releases".into())].into(),
            10,
            Some(target.clone()),
        )
        .await?;
    assert_eq!(registration.owner(), &owner);
    assert_eq!(registration.wake(), Some(&target));

    let now = 1_000;
    let snapshot = queue.snapshot(board, &owner).await?;
    assert!(!queue.reserve_wake(&snapshot, now).await?);
    let source = MatchSource {
        position: 11,
        watcher: "review".into(),
        thread: "thr-fixture".into(),
    };
    assert!(queue.advance(&snapshot, 11, vec![source]).await?);
    let snapshot = queue.snapshot(board, &owner).await?;
    assert!(queue.reserve_wake(&snapshot, now).await?);
    assert!(!queue.reserve_wake(&snapshot, now).await?);
    drop(store);

    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    let snapshot = queue.snapshot(board, &owner).await?;
    assert_eq!(snapshot.registration(), Some(&registration));
    assert_eq!(snapshot.claimable(now)[0].source.position, 11);
    let retry_due = now + 5_000;
    assert!(!snapshot.wake_due(retry_due - 1));
    assert!(snapshot.wake_due(retry_due));

    queue
        .register_with_wake(board, &access, registration.watch.clone(), 20, Some(target.clone()))
        .await?;
    let snapshot = queue.snapshot(board, &owner).await?;
    assert!(!snapshot.wake_due(retry_due - 1));
    let replacement = VercelWakeTarget {
        path: "/changed".into(),
        ..target
    };
    queue
        .register_with_wake(
            board,
            &access,
            registration.watch.clone(),
            20,
            Some(replacement.clone()),
        )
        .await?;
    assert!(!queue.reserve_wake(&snapshot, retry_due).await?);
    let snapshot = queue.snapshot(board, &owner).await?;
    assert_eq!(snapshot.registration().and_then(|item| item.wake()), Some(&replacement));
    assert!(queue.reserve_wake(&snapshot, now).await?);
    let pull_registration = queue.register(board, &access, registration.watch, 20).await?;
    assert!(pull_registration.wake().is_none());
    let snapshot = queue.snapshot(board, &owner).await?;
    assert_eq!(snapshot.claimable(now)[0].source.position, 11);
    assert!(!queue.reserve_wake(&snapshot, retry_due).await?);
    Ok(())
}

fn workload(name: &str) -> anyhow::Result<(Principal, AccessContext)> {
    let owner = Principal::Workload(name.to_owned().try_into()?);
    let access = AccessContext {
        principal: owner.clone(),
        github: None,
        groups: Default::default(),
        role_cap: Default::default(),
        delegated_cap: None,
    };
    Ok((owner, access))
}

fn source(position: u64, thread: &str) -> MatchSource {
    MatchSource {
        position,
        watcher: "review".into(),
        thread: thread.into(),
    }
}

#[tokio::test]
async fn legacy_json_journal_replays_and_accepts_new_commands() -> anyhow::Result<()> {
    let board = "brd-01jd0000000000000000000000";
    let (owner, _) = workload("legacy")?;
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let queue = store.pull_watchers().await?;
    let subject = format!(
        "trogonai.board.v1.pull_watchers.{board}.{}",
        hex::encode(Sha256::digest(serde_json::to_vec(&owner)?))
    );
    let entries = [
        json!({"Registered": {"owner": {"workload": "legacy"}, "activation": 10, "watch": {"review": "releases"}, "hash": "legacy-hash"}}),
        json!({"Scanned": {"through": 12, "matches": [
            {"id": "m11", "source": {"position": 11, "watcher": "review", "thread": "a"}, "attempts": 0, "lease": null, "retry_at_ms": null},
            {"id": "m12", "source": {"position": 12, "watcher": "review", "thread": "b"}, "attempts": 0, "lease": null, "retry_at_ms": null}
        ]}}),
        json!({"Changed": [{"Set": {"id": "m12", "source": {"position": 12, "watcher": "review", "thread": "b"}, "attempts": 2, "lease": null, "retry_at_ms": 5000}}]}),
    ];
    for entry in entries {
        js.publish(subject.clone(), serde_json::to_vec(&entry)?.into())
            .await?
            .await?;
    }

    let snapshot = queue.snapshot(board, &owner).await?;
    let registration = snapshot.registration().context("legacy registration")?;
    assert_eq!(registration.hash, "legacy-hash");
    assert_eq!(snapshot.after(), 12);
    let ready: Vec<_> = snapshot.claimable(1_000).into_iter().map(|item| item.id).collect();
    assert_eq!(ready, ["m11"]);
    let checks = vec![ClaimCheck {
        id: "m11".into(),
        visible: true,
    }];
    let leased = queue
        .claim(&snapshot, 1_000, 10, checks)
        .await?
        .and_then(|mut matches| matches.pop())
        .context("lease on a legacy journal")?;
    assert_eq!(leased.id, "m11");
    queue
        .ack(board, &owner, &leased.id, &leased.lease, false, 1_000)
        .await?;
    let stream = js.get_stream("BOARD_PULL_WATCHERS").await?;
    let appended = stream.get_last_raw_message_by_subject(&subject).await?;
    assert_eq!(appended.sequence, 5);
    assert!(
        !appended.headers.is_empty(),
        "runtime appends carry an event type header"
    );
    drop(store);

    let store = Store::open(js).await?;
    let snapshot = store.pull_watchers().await?.snapshot(board, &owner).await?;
    assert_eq!(
        snapshot.registration().map(|item| item.hash.as_str()),
        Some("legacy-hash")
    );
    assert!(snapshot.claimable(4_999).is_empty());
    let ready: Vec<_> = snapshot.claimable(5_000).into_iter().map(|item| item.id).collect();
    assert_eq!(ready, ["m12"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_claims_lease_each_match_exactly_once() -> anyhow::Result<()> {
    let board = "brd-01jd0000000000000000000000";
    let (owner, access) = workload("claimer")?;
    let broker = common::Server::start().await;
    let store = Arc::new(Store::open(broker.jetstream().await).await?);
    let queue = store.pull_watchers().await?;
    queue
        .register(board, &access, [("review".into(), "releases".into())].into(), 10)
        .await?;
    let snapshot = queue.snapshot(board, &owner).await?;
    let sources = ["a", "b", "c", "d"]
        .into_iter()
        .zip(11..)
        .map(|(thread, position)| source(position, thread))
        .collect();
    assert!(queue.advance(&snapshot, 14, sources).await?);

    let now = 1_000;
    let workers = (0..8).map(|_| {
        let store = store.clone();
        let owner = owner.clone();
        tokio::spawn(async move {
            let queue = store.pull_watchers().await?;
            let mut leased = Vec::new();
            loop {
                let snapshot = queue.snapshot(board, &owner).await?;
                let checks: Vec<_> = snapshot
                    .claimable(now)
                    .into_iter()
                    .map(|item| ClaimCheck {
                        id: item.id,
                        visible: true,
                    })
                    .collect();
                if checks.is_empty() {
                    return anyhow::Ok(leased);
                }
                if let Some(matches) = queue.claim(&snapshot, now, 1, checks).await? {
                    leased.extend(matches.into_iter().map(|item| item.id));
                }
            }
        })
    });
    let mut leased = Vec::new();
    for worker in join_all(workers).await {
        leased.extend(worker??);
    }
    let total = leased.len();
    let unique: BTreeSet<_> = leased.into_iter().collect();
    assert_eq!(total, 4, "every match is leased exactly once");
    assert_eq!(unique.len(), 4);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_wake_reservations_admit_one_dispatcher() -> anyhow::Result<()> {
    let board = "brd-01jd0000000000000000000000";
    let (owner, access) = workload("waker")?;
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    let target = VercelWakeTarget {
        team_id: "team_fixture".into(),
        project_id: "prj_fixture".into(),
        environment: "preview".into(),
        path: "/board".into(),
        branch: None,
    };
    queue
        .register_with_wake(
            board,
            &access,
            [("review".into(), "releases".into())].into(),
            10,
            Some(target),
        )
        .await?;
    let snapshot = queue.snapshot(board, &owner).await?;
    assert!(queue.advance(&snapshot, 11, vec![source(11, "a")]).await?);
    let snapshot = queue.snapshot(board, &owner).await?;
    let reserved = join_all((0..8).map(|_| queue.reserve_wake(&snapshot, 1_000))).await;
    let admitted = reserved
        .into_iter()
        .collect::<anyhow::Result<Vec<_>>>()?
        .into_iter()
        .filter(|admitted| *admitted)
        .count();
    assert_eq!(admitted, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_identical_registrations_record_one_registration() -> anyhow::Result<()> {
    let board = "brd-01jd0000000000000000000000";
    let (owner, access) = workload("registrar")?;
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let queue = store.pull_watchers().await?;
    let watch: board_runtime::pull_watchers::WatchDefinitions = [("review".into(), "releases".into())].into();
    let registered = join_all((0..6).map(|_| queue.register(board, &access, watch.clone(), 10))).await;
    let registered = registered.into_iter().collect::<anyhow::Result<Vec<_>>>()?;
    assert!(registered.windows(2).all(|pair| pair[0] == pair[1]));
    let stream = js.get_stream("BOARD_PULL_WATCHERS").await?;
    assert_eq!(stream.get_info().await?.state.messages, 1);
    assert_eq!(queue.snapshot(board, &owner).await?.registration(), registered.first());
    Ok(())
}
