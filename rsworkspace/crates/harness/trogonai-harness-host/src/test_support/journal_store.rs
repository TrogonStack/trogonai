//! Journal store cases every [`JournalStore`] implementation must pass.
//!
//! A store's own test file implements [`Fixture`] and invokes
//! [`journal_store_cases!`](crate::journal_store_cases) to declare one test
//! per case. Each case gets a fresh fixture, so cases never share a journal.
//! The cases expect a store that keeps blobs.

use std::future::Future;

use trogonai_harness_types::hash::ContentHash;

use crate::journal::{JournalCursor, JournalId, JournalSequence, JournalStore, JournalStoreError, LoadBounds};

/// A store under test, plus the host operation that fences its writers.
pub trait Fixture {
    /// The store under test.
    fn store(&self) -> &dyn JournalStore;

    /// Advances the writer epoch of `id`, fencing every older writer without
    /// losing the durable prefix, as a host takeover does.
    fn takeover(&self, id: &JournalId) -> impl Future<Output = Result<JournalCursor, JournalStoreError>> + Send;
}

fn id() -> JournalId {
    JournalId::new("contract-session").unwrap()
}

/// Appends `events` in order from the journal's current cursor.
pub async fn append_all(store: &dyn JournalStore, id: &JournalId, events: &[&[u8]]) -> JournalCursor {
    let mut cursor = store.load(id, LoadBounds::default()).await.unwrap().cursor;
    for event in events {
        cursor = store.append(id, cursor, event).await.unwrap();
    }
    cursor
}

async fn events(store: &dyn JournalStore, id: &JournalId) -> Vec<Vec<u8>> {
    store.load(id, LoadBounds::default()).await.unwrap().events
}

pub async fn fresh_journal_loads_empty_at_the_first_epoch(fixture: &impl Fixture) {
    let load = fixture.store().load(&id(), LoadBounds::default()).await.unwrap();
    assert_eq!(load.cursor, JournalCursor::INITIAL);
    assert_eq!(load.snapshot, None);
    assert!(load.events.is_empty());
}

pub async fn appends_load_back_in_order(fixture: &impl Fixture) {
    let store = fixture.store();
    let cursor = append_all(store, &id(), &[b"one", b"two", b"three"]).await;
    assert_eq!(cursor.sequence, JournalSequence::new(3));
    assert_eq!(cursor.epoch, JournalCursor::INITIAL.epoch);
    let load = store.load(&id(), LoadBounds::default()).await.unwrap();
    assert_eq!(load.cursor, cursor);
    assert_eq!(load.events, [b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]);
}

pub async fn append_from_a_stale_cursor_is_fenced(fixture: &impl Fixture) {
    let store = fixture.store();
    append_all(store, &id(), &[b"one", b"two"]).await;
    assert_eq!(
        store.append(&id(), JournalCursor::INITIAL, b"late").await,
        Err(JournalStoreError::Fenced),
        "an append from before the first event never lands",
    );
    let ahead = JournalCursor {
        sequence: JournalSequence::new(5),
        ..JournalCursor::INITIAL
    };
    assert_eq!(
        store.append(&id(), ahead, b"ahead").await,
        Err(JournalStoreError::Fenced)
    );
    assert_eq!(events(store, &id()).await, [b"one".to_vec(), b"two".to_vec()]);
}

pub async fn exact_retry_returns_the_original_receipt_without_writing_again(fixture: &impl Fixture) {
    let store = fixture.store();
    let before = append_all(store, &id(), &[b"one"]).await;
    let receipt = store.append(&id(), before, b"two").await.unwrap();
    assert_eq!(store.append(&id(), before, b"two").await, Ok(receipt));
    assert_eq!(events(store, &id()).await, [b"one".to_vec(), b"two".to_vec()]);
    assert_eq!(store.load(&id(), LoadBounds::default()).await.unwrap().cursor, receipt);
}

pub async fn different_bytes_at_a_retried_position_conflict(fixture: &impl Fixture) {
    let store = fixture.store();
    let before = append_all(store, &id(), &[b"one"]).await;
    store.append(&id(), before, b"two").await.unwrap();
    assert_eq!(
        store.append(&id(), before, b"other").await,
        Err(JournalStoreError::ConflictingAppend)
    );
    assert_eq!(events(store, &id()).await, [b"one".to_vec(), b"two".to_vec()]);
}

pub async fn checkpoint_replaces_the_prefix_and_keeps_appending_after_it(fixture: &impl Fixture) {
    let store = fixture.store();
    let cursor = append_all(store, &id(), &[b"one", b"two"]).await;
    store.checkpoint(&id(), cursor, b"snapshot-2").await.unwrap();
    let load = store.load(&id(), LoadBounds::default()).await.unwrap();
    assert_eq!(load.cursor, cursor);
    assert_eq!(load.snapshot.as_deref(), Some(&b"snapshot-2"[..]));
    assert!(load.events.is_empty());

    let next = store.append(&id(), cursor, b"three").await.unwrap();
    assert_eq!(next.sequence, JournalSequence::new(3));
    store.checkpoint(&id(), next, b"snapshot-3").await.unwrap();
    let after = store.append(&id(), next, b"four").await.unwrap();
    let load = store.load(&id(), LoadBounds::default()).await.unwrap();
    assert_eq!(load.cursor, after);
    assert_eq!(load.snapshot.as_deref(), Some(&b"snapshot-3"[..]));
    assert_eq!(load.events, [b"four".to_vec()]);
}

pub async fn retry_identity_survives_a_checkpoint(fixture: &impl Fixture) {
    let store = fixture.store();
    let before = append_all(store, &id(), &[b"one"]).await;
    let receipt = store.append(&id(), before, b"two").await.unwrap();
    store.checkpoint(&id(), receipt, b"snapshot").await.unwrap();
    assert_eq!(store.append(&id(), before, b"two").await, Ok(receipt));
    assert_eq!(
        store.append(&id(), before, b"other").await,
        Err(JournalStoreError::ConflictingAppend)
    );
    let load = store.load(&id(), LoadBounds::default()).await.unwrap();
    assert_eq!(load.snapshot.as_deref(), Some(&b"snapshot"[..]));
    assert!(load.events.is_empty());
}

pub async fn checkpoint_from_a_stale_cursor_is_fenced(fixture: &impl Fixture) {
    let store = fixture.store();
    let stale = append_all(store, &id(), &[b"one"]).await;
    store.append(&id(), stale, b"two").await.unwrap();
    assert_eq!(
        store.checkpoint(&id(), stale, b"snapshot").await,
        Err(JournalStoreError::Fenced)
    );
    let load = store.load(&id(), LoadBounds::default()).await.unwrap();
    assert_eq!(load.snapshot, None);
    assert_eq!(load.events, [b"one".to_vec(), b"two".to_vec()]);
}

pub async fn takeover_fences_older_writers_and_keeps_the_prefix(fixture: &impl Fixture) {
    let store = fixture.store();
    let before = append_all(store, &id(), &[b"one"]).await;
    let old = store.append(&id(), before, b"two").await.unwrap();
    let bytes = b"turn";
    let digest = ContentHash::of(bytes);

    let new = fixture.takeover(&id()).await.unwrap();
    assert!(new.epoch > old.epoch);
    assert_eq!(new.sequence, old.sequence);

    assert_eq!(store.append(&id(), old, b"three").await, Err(JournalStoreError::Fenced));
    assert_eq!(
        store.append(&id(), before, b"two").await,
        Err(JournalStoreError::Fenced),
        "a retry from a fenced epoch is fenced too",
    );
    assert_eq!(
        store.checkpoint(&id(), old, b"snapshot").await,
        Err(JournalStoreError::Fenced)
    );
    assert_eq!(store.put_blob_at_epoch(&id(), new.epoch, &digest, bytes).await, Ok(()));
    assert_eq!(
        store.put_blob_at_epoch(&id(), old.epoch, &digest, bytes).await,
        Err(JournalStoreError::Fenced),
        "a stored blob does not let a fenced writer through",
    );
    assert_eq!(
        store.get_blob_at_epoch(&id(), old.epoch, &digest).await,
        Err(JournalStoreError::Fenced)
    );

    let load = store.load(&id(), LoadBounds::default()).await.unwrap();
    assert_eq!(load.cursor, new);
    assert_eq!(load.events, [b"one".to_vec(), b"two".to_vec()]);
    let next = store.append(&id(), new, b"three").await.unwrap();
    assert_eq!(next.epoch, new.epoch);
    assert_eq!(next.sequence, JournalSequence::new(3));
}

pub async fn load_refuses_past_its_bounds_without_truncating(fixture: &impl Fixture) {
    let store = fixture.store();
    let cursor = append_all(store, &id(), &[b"one", b"two", b"three"]).await;
    assert_eq!(
        store.load(&id(), LoadBounds::new(1024, 2).unwrap()).await,
        Err(JournalStoreError::TooLarge)
    );
    assert_eq!(
        store.load(&id(), LoadBounds::new(10, 8).unwrap()).await,
        Err(JournalStoreError::TooLarge)
    );
    store.checkpoint(&id(), cursor, &[0; 64]).await.unwrap();
    assert_eq!(
        store.load(&id(), LoadBounds::new(32, 8).unwrap()).await,
        Err(JournalStoreError::TooLarge),
        "the snapshot counts toward the byte bound",
    );
    let exact = store.load(&id(), LoadBounds::new(64, 1).unwrap()).await.unwrap();
    assert_eq!(exact.cursor, cursor);
}

pub async fn blobs_round_trip_by_digest(fixture: &impl Fixture) {
    let store = fixture.store();
    let bytes = b"history turn";
    let digest = ContentHash::of(bytes);
    assert_eq!(store.put_blob(&id(), &digest, bytes).await, Ok(()));
    assert_eq!(
        store.put_blob(&id(), &digest, bytes).await,
        Ok(()),
        "storing again changes nothing"
    );
    assert_eq!(store.get_blob(&id(), &digest).await, Ok(Some(bytes.to_vec())));
    assert_eq!(store.get_blob(&id(), &ContentHash::of(b"missing")).await, Ok(None));
    let other = JournalId::new("contract-other").unwrap();
    assert_eq!(
        store.get_blob(&other, &digest).await,
        Ok(None),
        "blobs belong to one journal"
    );
}

pub async fn epoch_scoped_blobs_need_the_current_epoch_and_their_digest(fixture: &impl Fixture) {
    let store = fixture.store();
    let epoch = JournalCursor::INITIAL.epoch;
    let bytes = b"history turn";
    let digest = ContentHash::of(bytes);
    assert_eq!(store.put_blob_at_epoch(&id(), epoch, &digest, bytes).await, Ok(()));
    assert_eq!(
        store.get_blob_at_epoch(&id(), epoch, &digest).await,
        Ok(Some(bytes.to_vec()))
    );
    assert_eq!(
        store
            .put_blob_at_epoch(&id(), epoch, &ContentHash::of(b"other"), bytes)
            .await,
        Err(JournalStoreError::Invalid)
    );
    let later = epoch.successor().unwrap();
    assert_eq!(
        store.put_blob_at_epoch(&id(), later, &digest, bytes).await,
        Err(JournalStoreError::Fenced),
        "an epoch the host never issued is not current either",
    );
}

pub async fn journals_are_isolated(fixture: &impl Fixture) {
    let store = fixture.store();
    let other = JournalId::new("contract-other").unwrap();
    append_all(store, &id(), &[b"one", b"two"]).await;
    let cursor = append_all(store, &other, &[b"elsewhere"]).await;
    assert_eq!(cursor.sequence, JournalSequence::new(1));
    assert_eq!(events(store, &other).await, [b"elsewhere".to_vec()]);
    fixture.takeover(&other).await.unwrap();
    let load = store.load(&id(), LoadBounds::default()).await.unwrap();
    assert_eq!(
        load.cursor.epoch,
        JournalCursor::INITIAL.epoch,
        "a takeover fences one journal"
    );
    assert_eq!(load.events.len(), 2);
}

/// Declares one test per case. `$fixture` is an expression evaluating to a
/// future of a fresh [`Fixture`]; `$block_on` drives a future to completion on
/// the runtime the store needs.
#[macro_export]
macro_rules! journal_store_cases {
    ($block_on:path, $fixture:expr) => {
        $crate::journal_store_cases!(@cases $block_on, $fixture;
            fresh_journal_loads_empty_at_the_first_epoch,
            appends_load_back_in_order,
            append_from_a_stale_cursor_is_fenced,
            exact_retry_returns_the_original_receipt_without_writing_again,
            different_bytes_at_a_retried_position_conflict,
            checkpoint_replaces_the_prefix_and_keeps_appending_after_it,
            retry_identity_survives_a_checkpoint,
            checkpoint_from_a_stale_cursor_is_fenced,
            takeover_fences_older_writers_and_keeps_the_prefix,
            load_refuses_past_its_bounds_without_truncating,
            blobs_round_trip_by_digest,
            epoch_scoped_blobs_need_the_current_epoch_and_their_digest,
            journals_are_isolated,
        );
    };
    (@cases $block_on:path, $fixture:expr; $($case:ident,)+) => {
        $(
            #[test]
            fn $case() {
                $block_on(async {
                    let fixture = $fixture.await;
                    $crate::test_support::journal_store::$case(&fixture).await;
                });
            }
        )+
    };
}
