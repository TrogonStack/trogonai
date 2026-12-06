use std::sync::atomic::{AtomicI64, Ordering};

use super::*;
use trogon_nats::jetstream::NativeKvKey;

#[test]
fn default_constructor_matches_new() {
    let _: InMemoryReplayStore = InMemoryReplayStore::default();
}

#[tokio::test(flavor = "current_thread")]
async fn first_insert_then_replay_fails() {
    let store = InMemoryReplayStore::new();
    assert!(store.check_and_insert("k1", 60).await.unwrap());
    assert!(!store.check_and_insert("k1", 60).await.unwrap());
}

#[tokio::test(flavor = "current_thread")]
async fn poisoned_mutex_yields_typed_error() {
    // Regression: previously the error path stringified PoisonError into
    // Backend(String). Verify that a poisoned mutex now lands in the
    // dedicated MutexPoisoned variant — callers can match on it.
    let store = std::sync::Arc::new(InMemoryReplayStore::new());
    let s2 = std::sync::Arc::clone(&store);
    let _ = std::thread::spawn(move || {
        let _guard = s2.inner.lock().expect("acquire");
        panic!("intentional poison");
    })
    .join();
    let err = store.check_and_insert("k", 60).await.unwrap_err();
    assert!(matches!(err, ReplayError::MutexPoisoned), "got {err:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn expires_after_ttl() {
    let now = std::sync::Arc::new(AtomicI64::new(1000));
    let now_c = now.clone();
    let store = InMemoryReplayStore::new().with_clock(move || now_c.load(Ordering::SeqCst));
    assert!(store.check_and_insert("k", 5).await.unwrap());
    now.store(1010, Ordering::SeqCst);
    assert!(store.check_and_insert("k", 5).await.unwrap());
}

#[tokio::test(flavor = "current_thread")]
async fn contains_reports_a_live_record_without_creating_one() {
    let store = InMemoryReplayStore::new();
    assert!(!store.contains("k").await.unwrap());
    assert!(store.check_and_insert("k", 60).await.unwrap());
    assert!(store.contains("k").await.unwrap());
    assert!(!store.contains("other").await.unwrap());
    assert!(store.check_and_insert("other", 60).await.unwrap());
}

#[tokio::test(flavor = "current_thread")]
async fn contains_stops_reporting_a_record_once_it_expires() {
    let now = std::sync::Arc::new(AtomicI64::new(1000));
    let now_c = now.clone();
    let store = InMemoryReplayStore::new().with_clock(move || now_c.load(Ordering::SeqCst));
    assert!(store.check_and_insert("k", 5).await.unwrap());
    now.store(1004, Ordering::SeqCst);
    assert!(store.contains("k").await.unwrap());
    now.store(1005, Ordering::SeqCst);
    assert!(!store.contains("k").await.unwrap());
}

#[tokio::test(flavor = "current_thread")]
async fn contains_reports_a_poisoned_mutex() {
    let store = std::sync::Arc::new(InMemoryReplayStore::new());
    let s2 = std::sync::Arc::clone(&store);
    let _ = std::thread::spawn(move || {
        let _guard = s2.inner.lock().expect("acquire");
        panic!("intentional poison");
    })
    .join();
    let err = store.contains("k").await.unwrap_err();
    assert!(matches!(err, ReplayError::MutexPoisoned), "got {err:?}");
}

#[test]
fn scoped_replay_key_is_a_valid_nats_kv_key_for_any_client_value() {
    let jkt = "NzbLsXh8uDCcd-6MNwXF4W_7noWXFZAfHkxZsRGC9Xs";
    for value in ["", "n-abc-1", "has:colons", "has spaces", "../..", "*.>", "\u{1F600}"] {
        let key = scoped_replay_key("nats-pop", jkt, value);
        assert!(NativeKvKey::new(key.as_str()).is_ok(), "{value:?} -> {key:?}");
    }
}

#[test]
fn scoped_replay_key_differs_per_signing_key() {
    assert_ne!(
        scoped_replay_key("nats-pop", "jkt-a", "same-nonce"),
        scoped_replay_key("nats-pop", "jkt-b", "same-nonce")
    );
}
