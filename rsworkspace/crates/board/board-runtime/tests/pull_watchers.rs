#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use anyhow::Context;
use board_domain::board::{AccessContext, GithubIdentity, Principal};
use board_runtime::{
    Store,
    pull_watchers::{ClaimCheck, MatchSource, PullWatcherError, VercelWakeTarget},
};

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
