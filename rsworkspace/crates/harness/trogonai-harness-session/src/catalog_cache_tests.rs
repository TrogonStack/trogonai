use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

fn session_id(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a valid identifier")
}

fn workspace(raw: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(raw).expect("an absolute root")
}

fn sessions_store() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::new();
    (Arc::clone(&dir), PrivateStore::new(dir))
}

fn visible_summary(id: &str) -> SessionSummary {
    let mut summary = SessionSummary::new(session_id(id), UnixMillis::new(1), UnixMillis::new(2), 3);
    summary.workspace_root = Some(workspace("/workspace"));
    summary.origin_workspace_root = Some(workspace("/origin"));
    summary.title = Some("Saved title".to_owned());
    summary.conversation_language = ConversationLanguage::new("en").expect("a language tag");
    summary
}

fn ranking_test_source(dir: &MemoryPrivateDir, id: &str) {
    let session = dir.put_dir(id, Mode::PRIVATE_DIR);
    for name in [
        "session.json",
        "events.jsonl",
        "authority.json",
        "commit.11111111111111111111111111111111.json",
    ] {
        session.put_file(name, b"{}\n", Mode::PRIVATE_FILE);
    }
}

#[test]
fn catalog_cache_round_trips_owned_rows_and_ignores_incomplete_observations() {
    let (_dir, store) = sessions_store();
    let writer = CatalogWriter::new(&store);
    let cancel = CancelToken::new();
    let entries = vec![
        CacheWriteEntry {
            fingerprint: Some([1; 32]),
            value: CacheWriteValue::Visible(visible_summary("visible")),
        },
        CacheWriteEntry {
            fingerprint: Some([2; 32]),
            value: CacheWriteValue::Excluded(session_id("private")),
        },
        CacheWriteEntry {
            fingerprint: None,
            value: CacheWriteValue::Excluded(session_id("temporary-failure")),
        },
    ];
    block_on(writer.save_picker(&entries, &cancel)).expect("a cache write");
    let loaded = block_on(LoadedCatalog::load(&store, &cancel)).expect("a cache read");
    assert!(loaded.present());
    assert_eq!(loaded.count(), 2);
    assert!(!loaded.contains(&session_id("temporary-failure")));
    let visible = loaded.reuse(&session_id("visible"), [1; 32]).expect("a visible row");
    assert_eq!(visible.value, CachedEntryValue::Visible(visible_summary("visible")));
    assert!(loaded.reuse(&session_id("visible"), [3; 32]).is_none());
    let excluded = loaded.reuse(&session_id("private"), [2; 32]).expect("an excluded row");
    assert_eq!(excluded.value, CachedEntryValue::Excluded(session_id("private")));
    cancel.cancel();
    assert!(matches!(
        block_on(writer.save_picker(&[], &cancel)),
        Err(CatalogCacheError::Cancelled)
    ));
    let retained = block_on(LoadedCatalog::load(&store, &CancelToken::new())).expect("still there");
    assert_eq!(retained.count(), 2);
}

#[test]
fn catalog_cache_corruption_and_duplicate_identifiers_require_rebuilding() {
    let (dir, store) = sessions_store();
    let writer = CatalogWriter::new(&store);
    let cancel = CancelToken::new();
    let duplicate = CacheWriteEntry {
        fingerprint: Some([4; 32]),
        value: CacheWriteValue::Excluded(session_id("duplicate")),
    };
    block_on(writer.save_picker(&[duplicate.clone(), duplicate], &cancel)).expect("a write");
    let invalid = block_on(LoadedCatalog::load(&store, &cancel)).expect("ignored");
    assert!(!invalid.present());
    dir.put_file(CATALOG_FILE, b"corrupt cache", Mode::PRIVATE_FILE);
    let corrupt = block_on(LoadedCatalog::load(&store, &cancel)).expect("ignored");
    assert!(!corrupt.present());
}

#[test]
fn catalog_existence_gate_ignores_missing_and_non_file_entries() {
    let (dir, store) = sessions_store();
    assert!(!block_on(catalog_file_exists(&store)));

    dir.put_dir(CATALOG_FILE, Mode::PRIVATE_DIR);
    assert!(!block_on(catalog_file_exists(&store)));

    let (dir, store) = sessions_store();
    dir.put_file(CATALOG_FILE, b"persisted", Mode::PRIVATE_FILE);
    assert!(block_on(catalog_file_exists(&store)));
}

#[test]
fn catalog_ranking_rows_roundtrip_isolate_kinds_and_survive_picker_publication() {
    let (dir, store) = sessions_store();
    ranking_test_source(&dir, "legacy");
    ranking_test_source(&dir, "picker");
    let writer = CatalogWriter::new(&store);
    let cancel = CancelToken::new();
    let generation = EventIdentifier::from_bytes([0x11; 16]);
    let stamp = block_on(ranking_fingerprint(&store, &session_id("legacy"), generation))
        .expect("a ranking fingerprint")
        .expect("present");
    let ranking = CacheWriteEntry {
        fingerprint: Some(stamp),
        value: CacheWriteValue::LegacyRanking(LegacyRanking {
            id: session_id("legacy"),
            workspace_root: workspace("/workspace"),
            updated_at_ms: UnixMillis::new(20),
            generation,
        }),
    };
    let picker_stamp = block_on(fingerprint(&store, &session_id("picker")))
        .expect("a picker fingerprint")
        .expect("present");
    let picker = CacheWriteEntry {
        fingerprint: Some(picker_stamp),
        value: CacheWriteValue::Excluded(session_id("picker")),
    };
    let legacy_picker = CacheWriteEntry {
        fingerprint: None,
        value: CacheWriteValue::Excluded(session_id("legacy")),
    };
    block_on(writer.save_ranking(std::slice::from_ref(&ranking), &cancel)).expect("ranking write");
    block_on(writer.save_picker(&[picker, legacy_picker], &cancel)).expect("picker write");
    block_on(writer.save_ranking(&[ranking], &cancel)).expect("ranking rewrite");
    let loaded = block_on(LoadedCatalog::load(&store, &cancel)).expect("loaded");
    assert_eq!(loaded.count(), 1);
    assert_eq!(loaded.ranking_count(), 1);
    assert!(!loaded.contains(&session_id("legacy")));
    assert!(loaded.contains(&session_id("picker")));
    assert!(loaded.reuse(&session_id("legacy"), stamp).is_none());
    assert!(loaded.reuse_ranking(&session_id("picker"), picker_stamp).is_none());
    assert!(loaded.reuse_ranking(&session_id("legacy"), [0; 32]).is_none());
    let reused = loaded.reuse_ranking(&session_id("legacy"), stamp).expect("ranking row");
    assert_eq!(
        reused.value,
        CachedEntryValue::LegacyRanking(LegacyRanking {
            id: session_id("legacy"),
            workspace_root: workspace("/workspace"),
            updated_at_ms: UnixMillis::new(20),
            generation,
        })
    );
}

fn ranking_stamp(store: &PrivateStore) -> Result<Option<Fingerprint>, CatalogCacheError> {
    block_on(ranking_fingerprint(
        store,
        &session_id("legacy"),
        EventIdentifier::from_bytes([0x11; 16]),
    ))
}

#[test]
fn a_host_that_cannot_say_which_store_a_session_is_in_has_no_ranking() {
    let dir = MemoryPrivateDir::new();
    ranking_test_source(&dir, "legacy");
    let store =
        PrivateStore::new(trogonai_harness_host::private_state::counting::CountingPrivateDir::wrap_without_device(dir));

    assert!(matches!(
        ranking_stamp(&store),
        Err(CatalogCacheError::RankingUnavailable)
    ));
}

#[test]
fn a_copied_session_and_a_same_size_rewrite_are_each_new_to_the_ranking() {
    let (dir, store) = sessions_store();
    ranking_test_source(&dir, "legacy");
    let original = ranking_stamp(&store).expect("a stamp").expect("present");

    let source = dir.dir("legacy").expect("the session");
    let copied: Vec<_> = source
        .names()
        .into_iter()
        .map(|name| {
            let bytes = source.read(&name).expect("a file");
            (name, bytes)
        })
        .collect();
    block_on(dir.remove_child_tree(&leaf("legacy"))).expect("removed");
    let copy = dir.put_dir("legacy", Mode::PRIVATE_DIR);
    for (name, bytes) in copied {
        copy.put_file(&name, bytes, Mode::PRIVATE_FILE);
    }
    let restored = ranking_stamp(&store).expect("a stamp").expect("present");
    assert_ne!(original, restored);

    let session = block_on(store.handle().open_child_dir(&leaf("legacy")))
        .expect("opens")
        .expect("is there");
    let mut events = block_on(session.open_existing_child_file(&leaf("events.jsonl")))
        .expect("opens")
        .expect("is there");
    block_on(events.write_at(0, b"[]\n")).expect("rewritten in place");
    let rewritten = ranking_stamp(&store).expect("a stamp").expect("present");
    assert_ne!(restored, rewritten);
}

fn leaf(name: &str) -> trogonai_harness_host::private_state::LeafName {
    trogonai_harness_host::private_state::LeafName::new(name).expect("a test name is a leaf name")
}
