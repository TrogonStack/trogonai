use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use nkeys::{KeyPair, XKey};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_key_custody::journal_generation::JournalStore;

use super::{require_pair, settle, supervise_both};
use crate::TenantAccount;
use crate::journal_lease_access::JournalLeaseScope;
use crate::journal_lease_issuer::{JournalIssuerError, JournalLeaseInventory};

const WAIT: Duration = Duration::from_secs(5);

fn account() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant")
}

fn inventory_for(tenant: &TenantAccount, store: JournalStore) -> JournalLeaseInventory {
    let subject = format!(
        "{}.sealing.v1.lease.service.writer.{}.seal",
        tenant.as_str(),
        store.as_str()
    );
    JournalLeaseInventory::new(
        tenant.clone(),
        store,
        NonZeroUsize::new(1).expect("capacity"),
        [JournalLeaseScope::parse(&subject).expect("scope")],
    )
    .expect("inventory")
}

#[test]
fn construction_requires_complementary_stores_under_one_tenant_with_separate_keys() {
    let tenant = account();
    let primary = inventory_for(&tenant, JournalStore::PrimaryCompletions);
    let recoveries = inventory_for(&tenant, JournalStore::SenderRecoveries);
    let other = inventory_for(&account(), JournalStore::SenderRecoveries);
    let a = XKey::new();
    let b = XKey::new();
    require_pair(&primary, &a, &recoveries, &b).unwrap();
    for (left, right, key) in [
        (&primary, &other, &b),
        (&recoveries, &primary, &b),
        (&primary, &primary, &b),
        (&primary, &recoveries, &a),
    ] {
        assert!(matches!(
            require_pair(left, &a, right, key),
            Err(JournalIssuerError::Scope)
        ));
    }
}

#[tokio::test]
async fn readiness_requires_both_issuers_before_announcing() {
    let shutdown = CancellationToken::new();
    let stop = shutdown.child_token();
    let (primary_ready_tx, primary_ready_rx) = oneshot::channel();
    let (recoveries_ready_tx, recoveries_ready_rx) = oneshot::channel();
    let announced = Arc::new(AtomicBool::new(false));
    let announced_flag = Arc::clone(&announced);
    let primary_stop = stop.clone();
    let recoveries_stop = stop.clone();

    let running = tokio::spawn(supervise_both(
        shutdown.clone(),
        stop,
        async move {
            primary_stop.cancelled().await;
            Ok::<(), &'static str>(())
        },
        async move {
            recoveries_stop.cancelled().await;
            Ok::<(), &'static str>(())
        },
        primary_ready_rx,
        recoveries_ready_rx,
        move || announced_flag.store(true, Ordering::SeqCst),
    ));

    tokio::task::yield_now().await;
    assert!(!announced.load(Ordering::SeqCst), "announced before either issuer");
    primary_ready_tx.send(()).expect("primary ready");
    tokio::task::yield_now().await;
    assert!(
        !announced.load(Ordering::SeqCst),
        "announced before the sibling caught up"
    );
    recoveries_ready_tx.send(()).expect("recoveries ready");
    tokio::time::timeout(WAIT, async {
        while !announced.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both ready must announce");

    shutdown.cancel();
    tokio::time::timeout(WAIT, running)
        .await
        .expect("pair did not stop")
        .expect("pair task")
        .expect("clean shutdown");
}

#[tokio::test]
async fn one_issuer_failing_before_ready_cancels_the_sibling_without_announcing() {
    let shutdown = CancellationToken::new();
    let stop = shutdown.child_token();
    let (_primary_ready_tx, primary_ready_rx) = oneshot::channel();
    let (_recoveries_ready_tx, recoveries_ready_rx) = oneshot::channel();
    let announced = Arc::new(AtomicBool::new(false));
    let announced_flag = Arc::clone(&announced);
    let sibling_cancelled = Arc::new(AtomicBool::new(false));
    let sibling_flag = Arc::clone(&sibling_cancelled);
    let recoveries_stop = stop.clone();

    let stopped = tokio::time::timeout(
        WAIT,
        supervise_both(
            shutdown.clone(),
            stop,
            async { Err("primary-withdrawn") },
            async move {
                recoveries_stop.cancelled().await;
                sibling_flag.store(true, Ordering::SeqCst);
                Ok(())
            },
            primary_ready_rx,
            recoveries_ready_rx,
            move || announced_flag.store(true, Ordering::SeqCst),
        ),
    )
    .await
    .expect("fail-closed pair did not stop")
    .expect_err("primary failure was swallowed");

    assert_eq!(stopped, "primary-withdrawn");
    assert!(!announced.load(Ordering::SeqCst), "failed pair became ready");
    assert!(
        sibling_cancelled.load(Ordering::SeqCst),
        "sibling kept serving after authority loss"
    );
    assert!(!shutdown.is_cancelled(), "sibling cancellation is not shutdown");
}

#[tokio::test]
async fn shutdown_joins_both_issuers_cleanly() {
    let shutdown = CancellationToken::new();
    let stop = shutdown.child_token();
    let (primary_ready_tx, primary_ready_rx) = oneshot::channel();
    let (recoveries_ready_tx, recoveries_ready_rx) = oneshot::channel();
    let (announced_tx, announced_rx) = oneshot::channel();
    let joins = Arc::new(AtomicUsize::new(0));
    let primary_joins = Arc::clone(&joins);
    let recoveries_joins = Arc::clone(&joins);
    let primary_stop = stop.clone();
    let recoveries_stop = stop.clone();

    let running = tokio::spawn(supervise_both(
        shutdown.clone(),
        stop,
        async move {
            primary_ready_tx.send(()).expect("primary ready");
            primary_stop.cancelled().await;
            primary_joins.fetch_add(1, Ordering::SeqCst);
            Ok::<(), &'static str>(())
        },
        async move {
            recoveries_ready_tx.send(()).expect("recoveries ready");
            recoveries_stop.cancelled().await;
            recoveries_joins.fetch_add(1, Ordering::SeqCst);
            Ok::<(), &'static str>(())
        },
        primary_ready_rx,
        recoveries_ready_rx,
        move || {
            let _ = announced_tx.send(());
        },
    ));

    tokio::time::timeout(WAIT, announced_rx)
        .await
        .expect("pair did not become ready")
        .expect("ready signal");
    shutdown.cancel();
    tokio::time::timeout(WAIT, running)
        .await
        .expect("pair did not join")
        .expect("pair task")
        .expect("clean shutdown");
    assert_eq!(joins.load(Ordering::SeqCst), 2, "shutdown must join both issuers");
}

#[tokio::test]
async fn cancelled_startup_returns_without_announcing_readiness() {
    let shutdown = CancellationToken::new();
    let stop = shutdown.child_token();
    let (first, first_rx) = oneshot::channel();
    let (second, second_rx) = oneshot::channel();
    first.send(()).unwrap();
    second.send(()).unwrap();
    shutdown.cancel();
    let issuer = || async {
        stop.cancelled().await;
        Ok::<(), ()>(())
    };
    supervise_both(shutdown, stop.clone(), issuer(), issuer(), first_rx, second_rx, || {
        panic!("cancelled startup became ready")
    })
    .await
    .unwrap();
}

#[test]
fn settle_prefers_the_first_failure() {
    assert_eq!(settle::<&str>(Ok(()), Ok(())), Ok(()));
    assert_eq!(settle(Err("primary"), Ok(())), Err("primary"));
    assert_eq!(settle(Ok(()), Err("recoveries")), Err("recoveries"));
    assert_eq!(settle(Err("primary"), Err("recoveries")), Err("primary"));
}

#[tokio::test]
async fn withdrawal_after_readiness_stops_the_other_issuer() {
    let shutdown = CancellationToken::new();
    let stop = shutdown.child_token();
    let sibling = stop.clone();
    let (primary_tx, primary_rx) = oneshot::channel();
    let (recovery_tx, recovery_rx) = oneshot::channel();
    let (ready_tx, ready_rx) = oneshot::channel();
    let pair = supervise_both(
        shutdown.clone(),
        stop,
        async move {
            primary_tx.send(()).unwrap();
            sibling.cancelled().await;
            Ok(())
        },
        async move {
            recovery_tx.send(()).unwrap();
            ready_rx.await.unwrap();
            Err("withdrawn")
        },
        primary_rx,
        recovery_rx,
        move || ready_tx.send(()).unwrap(),
    );
    assert_eq!(tokio::time::timeout(WAIT, pair).await.unwrap(), Err("withdrawn"));
    assert!(!shutdown.is_cancelled());
}
