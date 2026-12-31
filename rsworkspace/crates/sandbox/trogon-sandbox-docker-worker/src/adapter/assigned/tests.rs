#![allow(clippy::expect_used)]

use super::*;
use std::time::Duration;
use tokio::time::Instant;

#[tokio::test(start_paused = true)]
async fn an_uncontended_authority_gate_still_locks_after_the_deadline() {
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let deadline = Instant::now();
    tokio::time::advance(Duration::from_secs(1)).await;
    let guard = acquire_cleanup_authority_gate(Arc::clone(&gate), deadline)
        .await
        .expect("an uncontended gate still acquires after the deadline");
    assert!(gate.try_lock().is_err(), "the returned guard must hold the gate");
    drop(guard);
}

#[tokio::test(start_paused = true)]
async fn a_spent_cleanup_budget_is_distinguished_from_an_authority_gate_timeout() {
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let held = Arc::clone(&gate).lock_owned().await;
    let deadline = Instant::now() + Duration::from_secs(25);
    tokio::time::advance(Duration::from_secs(25)).await;
    let error = acquire_cleanup_authority_gate(gate, deadline)
        .await
        .expect_err("an expired budget cannot acquire a held authority gate");
    assert!(error.to_string().contains("already spent"), "{error}");
    drop(held);
}

#[tokio::test(start_paused = true)]
async fn an_authority_gate_wait_that_runs_out_names_the_authority_gate() {
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let held = Arc::clone(&gate).lock_owned().await;
    let deadline = Instant::now() + Duration::from_secs(25);
    let error = acquire_cleanup_authority_gate(gate, deadline)
        .await
        .expect_err("a held authority gate times out");
    assert!(
        error.to_string().contains("waiting for the lease authority gate"),
        "{error}"
    );
    drop(held);
}
