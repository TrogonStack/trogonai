//! Tests for the native auth picker.

use super::*;
use std::sync::mpsc::channel;

#[test]
fn replacing_a_pending_sign_in_cancels_the_one_it_replaces() {
    let (seen, observed) = channel();
    let first = PendingLogin::spawn(ProviderId::Gateway, move |cancel, _| {
        while !cancel.is_cancelled() {
            std::thread::yield_now();
        }
        let _ = seen.send(());
    })
    .expect("worker starts");
    let mut slot = Some(first);
    slot = PendingLogin::spawn(ProviderId::Gateway, |_, _| {}).ok().or(slot);
    assert!(slot.is_some());
    assert!(
        observed.recv_timeout(std::time::Duration::from_secs(10)).is_ok(),
        "the replaced sign-in saw its cancellation"
    );
}

#[test]
fn a_sign_in_whose_worker_vanishes_reports_a_failure_instead_of_hanging() {
    let pending = PendingLogin::spawn(ProviderId::Gateway, |_, _| {}).expect("worker starts");
    pending.await_event();
    let events = loop {
        let events = pending.drain();
        if !events.is_empty() {
            break events;
        }
        std::thread::yield_now();
    };
    assert!(matches!(events.as_slice(), [LoginEvent::Finished(_)]));
}

#[test]
fn an_inventory_check_stays_pending_until_its_worker_finishes() {
    let (release, proceed) = channel();
    let (started, observed_start) = channel();
    let pending = PendingInventory::spawn(move || {
        started.send(()).expect("the test awaits the worker");
        proceed
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the test releases the inventory check");
        Err("the inventory source is unavailable".to_owned())
    })
    .expect("worker starts");
    observed_start
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the inventory check is running");

    assert!(pending.take().is_none(), "in-flight work has no result yet");

    release.send(()).expect("the inventory check is still running");
    pending.await_outcome();
    assert_eq!(
        pending.take(),
        Some(Err("the inventory source is unavailable".to_owned()))
    );
}
