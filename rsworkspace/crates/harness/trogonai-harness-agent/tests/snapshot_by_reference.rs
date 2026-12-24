//! Snapshots past the inline bound keep history turns in content-addressed blobs.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_executor::block_on;
use futures_util::FutureExt;
use serde_json::Value;
use trogonai_harness_agent::portable_journal::{Journal, JournalError, JournalEvent, MAX_EVENT_BYTES};
use trogonai_harness_host::journal::{
    JournalCursor, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::history::HistoryTurn;

/// The record size the test store reports, as a message broker would.
const RECORD_BYTES: usize = 512 * 1024;
/// Enough turns of this size cross [`RECORD_BYTES`] without much history.
const TURN_BYTES: usize = 22 * 1024;
/// Few turns of this size cross [`MAX_EVENT_BYTES`], since every append copies the state.
const LARGE_TURN_BYTES: usize = 256 * 1024;

fn id() -> JournalId {
    JournalId::new("session").unwrap()
}

fn fixture_events() -> Vec<Vec<u8>> {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/portable_journal/libtrogonai-journal-v1.json")).unwrap();
    fixture["plain"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| serde_json::to_vec(event).unwrap())
        .collect()
}

/// The fixture's interrupted turn, answered with `bytes` of distinct text.
fn turn(base: &HistoryTurn, index: usize, bytes: usize) -> HistoryTurn {
    let mut value = serde_json::to_value(base).unwrap();
    let mut text = format!("turn {index}: ");
    while text.len() < bytes {
        text.push_str(&format!("{index}-{} ", text.len()));
    }
    value.as_object_mut().unwrap().values_mut().next().unwrap()["assistant"] = Value::String(text);
    serde_json::from_value(value).unwrap()
}

/// Commits `count` distinct turns numbered from `from`.
async fn extend(journal: &mut Journal, from: usize, count: usize, bytes: usize) {
    let base = journal.state().history()[0].clone();
    for index in from..from + count {
        journal
            .append(JournalEvent::TurnCommitted(turn(&base, index, bytes)))
            .await
            .unwrap();
    }
}

/// The fixture's session with `turns` more committed turns of `bytes` each.
async fn grown(store: Arc<dyn JournalStore>, turns: usize, bytes: usize) -> Journal {
    let mut cursor = store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
    for event in fixture_events() {
        cursor = store.append(&id(), cursor, &event).await.unwrap();
    }
    let mut journal = Journal::open(store, id()).await.unwrap();
    let base = journal.state().open_turn().unwrap().checkpoint().interrupted_turn();
    journal
        .append(JournalEvent::TurnCommitted(turn(&base, 0, bytes)))
        .await
        .unwrap();
    extend(&mut journal, 1, turns - 1, bytes).await;
    journal
}

async fn snapshot_of(store: &dyn JournalStore) -> Vec<u8> {
    store
        .load(&id(), LoadBounds::default())
        .await
        .unwrap()
        .snapshot
        .unwrap()
}

/// Whether a snapshot names its history turns as blobs instead of holding them.
fn is_by_reference(snapshot: &[u8]) -> bool {
    let snapshot: Value = serde_json::from_slice(snapshot).unwrap();
    assert_eq!(snapshot["format"], "trogonai-session-journal");
    snapshot["history"][0].get("blob").is_some()
}

type Rewrite = Box<dyn Fn(Vec<u8>) -> Vec<u8> + Send + Sync>;

/// A view of a memory store with a broker-sized record limit that counts blob
/// writes and can rewrite what it returns for the snapshot or for blobs.
struct Observed {
    inner: MemoryJournalStore,
    puts: AtomicUsize,
    snapshot: Rewrite,
    blob: Rewrite,
}

impl Observed {
    fn of(inner: MemoryJournalStore) -> Self {
        Self {
            inner,
            puts: AtomicUsize::new(0),
            snapshot: Box::new(|bytes| bytes),
            blob: Box::new(|bytes| bytes),
        }
    }

    fn puts(&self) -> usize {
        self.puts.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl JournalStore for Observed {
    fn max_record_bytes(&self) -> usize {
        RECORD_BYTES
    }
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        let mut load = self.inner.load(id, bounds).await?;
        load.snapshot = load.snapshot.map(&self.snapshot);
        Ok(load)
    }
    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.inner.append(id, expected, event).await
    }
    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.inner.checkpoint(id, expected, snapshot).await
    }
    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.puts.fetch_add(1, Ordering::SeqCst);
        self.inner.put_blob(id, digest, bytes).await
    }
    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        Ok(self.inner.get_blob(id, digest).await?.map(&self.blob))
    }
}

/// A memory store that keeps no blobs: the trait's default blob methods refuse.
struct Blobless(MemoryJournalStore);

#[async_trait::async_trait]
impl JournalStore for Blobless {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.0.load(id, bounds).await
    }
    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.0.append(id, expected, event).await
    }
    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.0.checkpoint(id, expected, snapshot).await
    }
}

fn observed() -> Arc<Observed> {
    Arc::new(Observed::of(MemoryJournalStore::default()))
}

#[test]
fn a_small_snapshot_keeps_the_inline_format() {
    block_on(async {
        let store = observed();
        let mut journal = grown(store.clone(), 3, 1024).await;
        journal.snapshot().await.unwrap();
        let snapshot = snapshot_of(store.as_ref()).await;
        assert!(snapshot.len() <= RECORD_BYTES);
        assert!(!is_by_reference(&snapshot));
    });
}

#[test]
fn history_beyond_one_event_snapshots_by_reference_and_reopens_identically() {
    block_on(async {
        let store = observed();
        // About 5 MiB of history: more than one inline snapshot may hold.
        let mut journal = grown(store.clone(), 20, LARGE_TURN_BYTES).await;
        journal.snapshot().await.unwrap();
        let snapshot = snapshot_of(store.as_ref()).await;
        assert!(is_by_reference(&snapshot));
        assert!(
            snapshot.len() < MAX_EVENT_BYTES / 16,
            "manifest is {} bytes",
            snapshot.len()
        );
        let reopened = Journal::open(store, id()).await.unwrap();
        assert_eq!(reopened.state(), journal.state());
    });
}

#[test]
fn a_store_that_sets_no_record_size_keeps_snapshots_inline_up_to_one_event() {
    block_on(async {
        // Past a broker's record size but within one event: inline, as before.
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = grown(store.clone(), 40, TURN_BYTES).await;
        journal.snapshot().await.unwrap();
        assert!(!is_by_reference(&snapshot_of(store.as_ref()).await));
        // Past one event, where an inline snapshot is refused: by reference.
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = grown(store.clone(), 20, LARGE_TURN_BYTES).await;
        journal.snapshot().await.unwrap();
        assert!(is_by_reference(&snapshot_of(store.as_ref()).await));
        let reopened = Journal::open(store, id()).await.unwrap();
        assert_eq!(reopened.state(), journal.state());
    });
}

#[test]
fn a_missing_turn_blob_fails_the_open_instead_of_dropping_history() {
    block_on(async {
        let memory = MemoryJournalStore::default();
        let store = Arc::new(Observed::of(memory.clone()));
        let mut journal = grown(store.clone(), 40, TURN_BYTES).await;
        journal.snapshot().await.unwrap();
        memory.discard_blobs();
        assert!(matches!(Journal::open(store, id()).await, Err(JournalError::Invalid)));
    });
}

#[test]
fn a_later_checkpoint_stores_only_the_turns_it_has_not_stored() {
    block_on(async {
        let store = observed();
        let mut journal = grown(store.clone(), 40, TURN_BYTES).await;
        journal.snapshot().await.unwrap();
        let first = store.puts();
        assert_eq!(first, journal.state().history().len());
        extend(&mut journal, 10_000, 10, TURN_BYTES).await;
        journal.snapshot().await.unwrap();
        assert_eq!(store.puts() - first, 10);
    });
}

#[test]
fn an_owner_that_reopens_learns_stored_turns_from_the_snapshot_and_uploads_only_new_ones() {
    block_on(async {
        let store = observed();
        let mut journal = grown(store.clone(), 40, TURN_BYTES).await;
        journal.snapshot().await.unwrap();
        drop(journal);
        let before = store.puts();
        let mut successor = Journal::open(store.clone(), id()).await.unwrap();
        extend(&mut successor, 20_000, 5, TURN_BYTES).await;
        successor.snapshot().await.unwrap();
        assert_eq!(store.puts() - before, 5);
    });
}

#[test]
fn a_store_without_blobs_keeps_the_inline_bound() {
    block_on(async {
        let store = Arc::new(Blobless(MemoryJournalStore::default()));
        let mut journal = grown(store.clone(), 40, TURN_BYTES).await;
        // Over the inline threshold but under one event: still inline.
        journal.snapshot().await.unwrap();
        assert!(!is_by_reference(&snapshot_of(store.as_ref()).await));
        let store = Arc::new(Blobless(MemoryJournalStore::default()));
        let mut journal = grown(store, 20, LARGE_TURN_BYTES).await;
        assert_eq!(journal.snapshot().await, Err(JournalError::TooLarge));
    });
}

#[test]
fn rewriting_history_after_a_by_reference_snapshot_reopens_identically_without_reuploading_kept_turns() {
    block_on(async {
        let store = observed();
        let mut journal = grown(store.clone(), 40, TURN_BYTES).await;
        journal.snapshot().await.unwrap();
        let before = store.puts();
        let kept = journal.state().history()[..25].to_vec();
        journal.append(JournalEvent::HistoryReplaced(kept)).await.unwrap();
        journal.snapshot().await.unwrap();
        assert_eq!(store.puts(), before);
        let reopened = Journal::open(store, id()).await.unwrap();
        assert_eq!(reopened.state(), journal.state());
        assert_eq!(reopened.state().history().len(), 25);
    });
}

#[test]
fn a_rewrite_replayed_on_open_is_not_snapshotted_with_the_digests_of_the_history_it_replaced() {
    block_on(async {
        let store = observed();
        let mut journal = grown(store.clone(), 40, TURN_BYTES).await;
        journal.snapshot().await.unwrap();
        extend(&mut journal, 30_000, 1, TURN_BYTES).await;
        // Rewrite after the by-reference snapshot, then reopen: the rewrite is in the tail.
        let mut reordered = journal.state().history().to_vec();
        reordered.reverse();
        journal.append(JournalEvent::HistoryReplaced(reordered)).await.unwrap();
        drop(journal);
        let mut reopened = Journal::open(store.clone(), id()).await.unwrap();
        let live = reopened.state().clone();
        reopened.snapshot().await.unwrap();
        let again = Journal::open(store, id()).await.unwrap();
        assert_eq!(again.state(), &live);
    });
}

/// Snapshots a session by reference, then opens it through a view that rewrites
/// what the store returns.
fn open_tampered(
    snapshot: impl Fn(Vec<u8>) -> Vec<u8> + Send + Sync + 'static,
    blob: impl Fn(Vec<u8>) -> Vec<u8> + Send + Sync + 'static,
) -> Result<Journal, JournalError> {
    block_on(async {
        let honest = MemoryJournalStore::default();
        let mut journal = grown(Arc::new(Observed::of(honest.clone())), 40, TURN_BYTES).await;
        journal.snapshot().await.unwrap();
        assert!(is_by_reference(&snapshot_of(&honest).await));
        let tampered = Observed {
            snapshot: Box::new(snapshot),
            blob: Box::new(blob),
            ..Observed::of(honest)
        };
        Journal::open(Arc::new(tampered), id()).await
    })
}

fn manifest_edit(edit: impl Fn(&mut Value) + Send + Sync + 'static) -> impl Fn(Vec<u8>) -> Vec<u8> {
    move |snapshot| {
        let mut manifest: Value = serde_json::from_slice(&snapshot).unwrap();
        edit(&mut manifest);
        serde_json::to_vec(&manifest).unwrap()
    }
}

#[test]
fn an_untampered_copy_opens() {
    assert!(open_tampered(|snapshot| snapshot, |blob| blob).is_ok());
}

#[test]
fn a_blob_whose_bytes_do_not_match_its_digest_fails_the_open() {
    let flipped = |mut blob: Vec<u8>| {
        let last = blob.len() - 2;
        blob[last] ^= 1;
        blob
    };
    assert!(matches!(
        open_tampered(|snapshot| snapshot, flipped),
        Err(JournalError::Invalid)
    ));
}

#[test]
fn a_manifest_naming_a_blob_that_was_never_stored_fails_the_open() {
    let renamed = manifest_edit(|manifest| {
        manifest["history"][3]["blob"] = Value::String("ab".repeat(32));
    });
    assert!(matches!(
        open_tampered(renamed, |blob| blob),
        Err(JournalError::Invalid)
    ));
}

#[test]
fn a_manifest_from_a_newer_writer_is_refused_as_unsupported() {
    // Beyond every version band this reader knows.
    let newer = manifest_edit(|manifest| manifest["v"] = Value::from(25));
    assert!(matches!(
        open_tampered(newer, |blob| blob),
        Err(JournalError::UnsupportedVersion)
    ));
}

#[test]
fn a_manifest_entry_that_is_not_a_blob_reference_fails_the_open() {
    let malformed = manifest_edit(|manifest| {
        manifest["history"][0] = serde_json::json!({ "blob": "x", "extra": true });
    });
    assert!(matches!(
        open_tampered(malformed, |blob| blob),
        Err(JournalError::Invalid)
    ));
}

async fn last_event(store: &dyn JournalStore) -> Value {
    let load = store.load(&id(), LoadBounds::default()).await.unwrap();
    serde_json::from_slice(load.events.last().unwrap()).unwrap()
}

#[test]
fn a_history_replacement_beyond_one_event_is_written_by_reference_and_replays_on_open() {
    block_on(async {
        let store = observed();
        // About 5 MiB of history: replacing it inline would exceed one event.
        let mut journal = grown(store.clone(), 20, LARGE_TURN_BYTES).await;
        let mut reordered = journal.state().history().to_vec();
        reordered.reverse();
        journal.append(JournalEvent::HistoryReplaced(reordered)).await.unwrap();
        let event = last_event(store.as_ref()).await;
        assert_eq!(event["type"], "history_replaced");
        assert!(event["data"][0].get("blob").is_some());
        let reopened = Journal::open(store, id()).await.unwrap();
        assert_eq!(reopened.state(), journal.state());
    });
}

#[test]
fn a_history_replacement_after_a_by_reference_snapshot_uploads_no_kept_turn() {
    block_on(async {
        let store = observed();
        let mut journal = grown(store.clone(), 20, LARGE_TURN_BYTES).await;
        journal.snapshot().await.unwrap();
        let before = store.puts();
        let kept = journal.state().history()[2..].to_vec();
        journal.append(JournalEvent::HistoryReplaced(kept)).await.unwrap();
        assert_eq!(store.puts(), before);
        let reopened = Journal::open(store, id()).await.unwrap();
        assert_eq!(reopened.state(), journal.state());
    });
}

#[test]
fn a_store_without_blobs_refuses_a_history_replacement_beyond_one_event() {
    block_on(async {
        let mut journal = grown(Arc::new(Blobless(MemoryJournalStore::default())), 20, LARGE_TURN_BYTES).await;
        let before = journal.state().clone();
        let history = journal.state().history().to_vec();
        assert_eq!(
            journal.append(JournalEvent::HistoryReplaced(history)).await,
            Err(JournalError::TooLarge)
        );
        assert_eq!(journal.state(), &before);
    });
}

#[test]
fn a_failed_append_leaves_the_acknowledged_state_for_a_commit_and_for_a_rewrite() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = grown(store.clone(), 5, TURN_BYTES).await;
        let before = journal.state().clone();
        store.fail_next_append();
        assert!(
            journal
                .append(JournalEvent::TurnCommitted(before.history()[0].clone()))
                .await
                .is_err()
        );
        assert_eq!(journal.state(), &before);
        assert_eq!(journal.state().history().len(), before.history().len());

        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let mut reordered = before.history().to_vec();
        reordered.reverse();
        store.fail_next_append();
        assert!(journal.append(JournalEvent::HistoryReplaced(reordered)).await.is_err());
        assert_eq!(journal.state(), &before);
        assert_eq!(journal.state().history(), before.history());
    });
}

/// A store whose appends never complete, as a write still in flight.
struct Stalled(MemoryJournalStore);

#[async_trait::async_trait]
impl JournalStore for Stalled {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.0.load(id, bounds).await
    }
    async fn append(&self, _: &JournalId, _: JournalCursor, _: &[u8]) -> Result<JournalCursor, JournalStoreError> {
        futures_util::future::pending().await
    }
    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.0.checkpoint(id, expected, snapshot).await
    }
}

#[test]
fn an_append_dropped_mid_write_leaves_the_acknowledged_state() {
    block_on(async {
        let memory = MemoryJournalStore::default();
        drop(grown(Arc::new(memory.clone()), 5, TURN_BYTES).await);
        let mut journal = Journal::open(Arc::new(Stalled(memory)), id()).await.unwrap();
        let before = journal.state().clone();
        let extra = before.history()[0].clone();
        assert!(
            journal
                .append(JournalEvent::TurnCommitted(extra))
                .now_or_never()
                .is_none()
        );
        assert_eq!(journal.state(), &before);
        assert!(journal.is_poisoned());
    });
}
