use super::*;
use trogonai_harness_session::conversation_storage::{
    ConversationStorageError, import_legacy_snapshot_state, load_conversation_state_if_present,
};
use trogonai_harness_session::log::WritableSessionDir;

fn locked(dir: &Arc<MemoryPrivateDir>, harness: &Harness) -> WritableSessionDir {
    let store = PrivateStore::new(dir.clone());
    let lock = block_on(store.lock(
        &trogonai_harness_host::LeafName::new("session.lock").expect("the fixed lock"),
        Duration::ZERO,
        harness.clock.as_ref(),
        harness.timer.as_ref(),
        &harness.cancel,
    ))
    .expect("the actual session lock");
    WritableSessionDir::new(store, SessionId::new(SESSION).expect("the fixture id"), Some(lock))
}

fn direct_original(mode: Mode, present: bool) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let mut source = LEGACY_SNAPSHOT_V1.to_owned();
    source.push_str(&" ".repeat(65_537 - source.len()));
    if present {
        dir.put_file(MANIFEST_FILE, source.as_bytes().to_vec(), mode);
    }
    assert!(dir.read("session.legacy.json").is_none());
    let harness = Harness::new();
    let expected = super::source_continuity130_tests::expected_state(false);
    let session = block_on(import_legacy_snapshot_state(
        locked(&dir, &harness),
        expected.clone(),
        1,
        if present { source.len() as u64 } else { 0 },
        None,
        std::path::Path::new("/sessions"),
        &harness.entropy,
        &harness.tracer,
    ))
    .expect("a direct import preserves its original without a stable legacy backup");
    assert_eq!(session.state(), &expected);
    let store = session.log().store().clone();
    drop(session);
    let reopened = block_on(load_conversation_state_if_present(
        &store,
        &SessionId::new(SESSION).expect("id"),
    ))
    .expect("public read succeeds")
    .expect("a conversation exists");
    assert_eq!(reopened, expected);
    assert!(dir.read("session.legacy.json").is_none());
    for name in [
        "conversation-import.v7.json",
        "metadata.import-v7.preimage",
        "control.import-v7.write",
    ] {
        assert!(dir.read(name).is_none(), "owned resource {name} was cleaned");
    }
}

#[test]
fn direct_large_original_needs_no_legacy_backup130() {
    direct_original(Mode::PRIVATE_FILE, true);
}

#[test]
fn direct_large_0644_original_keeps_existing_admission_policy130() {
    direct_original(Mode::new(0o644), true);
}

#[test]
fn direct_absent_original_publishes_without_a_preimage130() {
    direct_original(Mode::PRIVATE_FILE, false);
}

#[test]
fn an_existing_metadata_preimage_is_never_adopted_or_chmodded130() {
    for mode in [Mode::PRIVATE_FILE, Mode::new(0o644)] {
        let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        dir.put_file(MANIFEST_FILE, LEGACY_SNAPSHOT_V1.as_bytes().to_vec(), Mode::new(0o644));
        dir.put_file(
            "metadata.import-v7.preimage",
            LEGACY_SNAPSHOT_V1.as_bytes().to_vec(),
            mode,
        );
        let harness = Harness::new();
        let writable = locked(&dir, &harness);
        let names = dir.names();
        let result = block_on(import_legacy_snapshot_state(
            writable,
            super::source_continuity130_tests::expected_state(false),
            1,
            LEGACY_SNAPSHOT_V1.len() as u64,
            None,
            std::path::Path::new("/sessions"),
            &harness.entropy,
            &harness.tracer,
        ));
        assert!(matches!(result, Err(ConversationStorageError::MigrationIncomplete)));
        assert_eq!(dir.names(), names);
        assert_eq!(dir.read(MANIFEST_FILE).as_deref(), Some(LEGACY_SNAPSHOT_V1.as_bytes()));
        assert_eq!(dir.mode_of(MANIFEST_FILE), Some(Mode::new(0o644)));
        assert_eq!(
            dir.read("metadata.import-v7.preimage").as_deref(),
            Some(LEGACY_SNAPSHOT_V1.as_bytes())
        );
        assert_eq!(dir.mode_of("metadata.import-v7.preimage"), Some(mode));
    }
}

#[test]
fn counting_preserves_known_identity_and_refuses_hidden_device_before_effects130() {
    for hide_device in [false, true] {
        let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        dir.put_file(MANIFEST_FILE, LEGACY_SNAPSHOT_V1.as_bytes().to_vec(), Mode::new(0o644));
        let counted = if hide_device {
            CountingPrivateDir::wrap_without_device(dir.clone())
        } else {
            CountingPrivateDir::wrap(dir.clone())
        };
        let store = PrivateStore::new(counted);
        let harness = Harness::new();
        let lock = block_on(store.lock(
            &trogonai_harness_host::LeafName::new("session.lock").unwrap(),
            Duration::ZERO,
            harness.clock.as_ref(),
            harness.timer.as_ref(),
            &harness.cancel,
        ))
        .unwrap();
        let names = dir.names();
        let expected = super::source_continuity130_tests::expected_state(false);
        let result = block_on(import_legacy_snapshot_state(
            WritableSessionDir::new(store.clone(), SessionId::new(SESSION).unwrap(), Some(lock)),
            expected.clone(),
            1,
            LEGACY_SNAPSHOT_V1.len() as u64,
            None,
            std::path::Path::new("/sessions"),
            &harness.entropy,
            &harness.tracer,
        ));
        if hide_device {
            assert!(matches!(result, Err(ConversationStorageError::MigrationIncomplete)));
            assert_eq!(dir.names(), names);
            assert_eq!(dir.read(MANIFEST_FILE).as_deref(), Some(LEGACY_SNAPSHOT_V1.as_bytes()));
            assert_eq!(dir.mode_of(MANIFEST_FILE), Some(Mode::new(0o644)));
        } else {
            let session = result.expect("ordinary counting preserves supported identity");
            assert_eq!(session.state(), &expected);
            drop(session);
            let reopened = block_on(load_conversation_state_if_present(
                &store,
                &SessionId::new(SESSION).unwrap(),
            ))
            .unwrap()
            .unwrap();
            assert_eq!(reopened, expected);
        }
    }
}
