use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Waker};
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Mode, PrivateDirHandle};

use super::*;

const SESSION_PATH: &str = "/sessions/01";

fn session() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let store = PrivateStore::new(dir.clone());
    (dir, store)
}

/// The store's own directory, reachable without opening the store first.
fn seeded(session_dir: &Arc<MemoryPrivateDir>) -> Arc<MemoryPrivateDir> {
    session_dir
        .put_dir("artifacts", Mode::PRIVATE_DIR)
        .put_dir("web-fetch", Mode::PRIVATE_DIR)
}

fn opened(session_dir: &PrivateStore) -> Store {
    block_on(Store::open(session_dir, SESSION_PATH)).expect("an empty store opens")
}

#[test]
fn what_a_fetch_left_behind_reads_back_byte_for_byte() {
    let (_dir, session_dir) = session();
    let mut store = opened(&session_dir);
    let clock = FixedClock::new();
    let entropy = FixedEntropy::repeating([0xab, 0x07]);

    let bytes = b"\x00pdf bytes\xff";
    let artifact =
        block_on(store.write(&clock, &entropy, "application/pdf", bytes)).expect("a store with room takes a write");

    assert_eq!(artifact.handle.as_str(), "artifact-0-ab07ab07ab07ab07.pdf");
    assert_eq!(artifact.mime_type, "application/pdf");
    assert_eq!(artifact.byte_count, bytes.len());
    assert_eq!(artifact.retention_scope, RetentionScope::Session);
    assert_eq!(
        artifact.display_path,
        "/sessions/01/artifacts/web-fetch/artifact-0-ab07ab07ab07ab07.pdf"
    );
    assert_eq!(store.id(), "/sessions/01/artifacts/web-fetch");

    let read_back = block_on(store.read(&artifact.handle, 1024)).expect("what was just written");
    assert_eq!(read_back, bytes);
    assert!(block_on(store.contains(&artifact.handle)).expect("a store that can be asked"));
}

#[test]
fn two_fetches_in_one_session_do_not_land_on_the_same_name() {
    let (_dir, session_dir) = session();
    let mut store = opened(&session_dir);
    let clock = FixedClock::new();
    let entropy = FixedEntropy::repeating([0xab, 0x07]);

    let first = block_on(store.write(&clock, &entropy, "image/png", b"one")).expect("a write");
    clock.advance(Duration::from_nanos(1));
    let second = block_on(store.write(&clock, &entropy, "image/png", b"two")).expect("a write");

    assert_ne!(first.handle, second.handle);
    assert_eq!(store.quota().file_count(), 2);
    assert_eq!(store.quota().used_bytes(), 6);
    assert_eq!(block_on(store.read(&first.handle, 16)).expect("the first"), b"one");
    assert_eq!(block_on(store.read(&second.handle, 16)).expect("the second"), b"two");
}

#[test]
fn a_store_counts_what_it_already_holds_when_it_opens() {
    let (dir, session_dir) = session();
    let store_dir = seeded(&dir);
    store_dir.put_file("artifact-1-aa.pdf", b"four".to_vec(), Mode::PRIVATE_FILE);
    store_dir.put_file("artifact-2-bb.png", b"seven!!".to_vec(), Mode::PRIVATE_FILE);

    let store = opened(&session_dir);

    assert_eq!(store.quota().file_count(), 2);
    assert_eq!(store.quota().used_bytes(), 11);
}

#[test]
fn a_write_that_was_interrupted_is_swept_rather_than_counted() {
    let (dir, session_dir) = session();
    let store_dir = seeded(&dir);
    store_dir.put_file("artifact-1-aa.pdf", b"kept".to_vec(), Mode::PRIVATE_FILE);
    store_dir.put_file(".artifact-1-aa.pdf.tmp.0001", b"partial".to_vec(), Mode::PRIVATE_FILE);

    let store = opened(&session_dir);

    assert_eq!(store.quota().file_count(), 1);
    assert_eq!(store.quota().used_bytes(), 4);
    assert_eq!(store_dir.names(), vec!["artifact-1-aa.pdf".to_owned()]);
}

#[test]
fn a_link_standing_where_an_artifact_should_be_is_not_believed() {
    let (dir, session_dir) = session();
    seeded(&dir).put_symlink("artifact-1-aa.pdf");

    assert_eq!(
        block_on(Store::open(&session_dir, SESSION_PATH)).expect_err("a link is not an artifact"),
        StoreError::Corrupt
    );
}

#[test]
fn a_name_this_store_would_never_hand_out_is_refused_rather_than_counted() {
    let (dir, session_dir) = session();
    seeded(&dir).put_file("notes.txt", b"hello".to_vec(), Mode::PRIVATE_FILE);

    assert_eq!(
        block_on(Store::open(&session_dir, SESSION_PATH)).expect_err("not an artifact name"),
        StoreError::Refused(ArtifactError::InvalidHandle)
    );
}

#[test]
fn a_store_already_holding_more_than_it_may_will_not_open() {
    let (dir, session_dir) = session();
    seeded(&dir).put_file("artifact-1-aa.pdf", b"too much".to_vec(), Mode::PRIVATE_FILE);

    let limits = Limits {
        max_bytes: 4,
        max_files: 8,
    };
    assert_eq!(
        block_on(Store::open_with_limits(&session_dir, SESSION_PATH, limits)).expect_err("a store over its ceiling"),
        StoreError::Refused(ArtifactError::QuotaExceeded)
    );
}

#[test]
fn a_fetch_that_would_put_the_store_over_is_refused_while_that_is_free() {
    let (_dir, session_dir) = session();
    let limits = Limits {
        max_bytes: 4,
        max_files: 8,
    };
    let mut store =
        block_on(Store::open_with_limits(&session_dir, SESSION_PATH, limits)).expect("an empty store opens");
    let clock = FixedClock::new();
    let entropy = FixedEntropy::repeating([0xab, 0x07]);

    assert_eq!(
        block_on(store.write(&clock, &entropy, "application/pdf", b"five!")).expect_err("more than the store may hold"),
        StoreError::Refused(ArtifactError::QuotaExceeded)
    );
    assert_eq!(store.quota().used_bytes(), 0);
    assert_eq!(store.quota().file_count(), 0);
}

#[test]
fn room_claimed_for_a_write_that_did_not_happen_is_given_back() {
    let (dir, session_dir) = session();
    let store_dir = seeded(&dir);
    let mut store = opened(&session_dir);
    store_dir.faults().fail_rename();

    let clock = FixedClock::new();
    let entropy = FixedEntropy::repeating([0xab, 0x07]);
    let failure = block_on(store.write(&clock, &entropy, "application/pdf", b"bytes"))
        .expect_err("a directory that will not take a rename");

    assert!(matches!(failure, StoreError::Durable(_)));
    assert_eq!(store.quota().used_bytes(), 0);
    assert_eq!(store.quota().file_count(), 0);
}

/// Room for exactly one five-byte artifact.
const ONE_ARTIFACT: Limits = Limits {
    max_bytes: 5,
    max_files: 1,
};

fn opened_for_one_artifact(session_dir: &PrivateStore) -> Store {
    block_on(Store::open_with_limits(session_dir, SESSION_PATH, ONE_ARTIFACT)).expect("an empty store opens")
}

fn write_five_bytes(store: &mut Store, name: &str) -> Result<Artifact, StoreError> {
    let handle = ArtifactHandle::parse(name).expect("a handle");
    block_on(store.write_with_handle(handle, "application/pdf", b"bytes"))
}

/// Starts a write and drops it at the first place it has to wait.
fn poll_once_and_drop(store: &mut Store, name: &str) {
    let handle = ArtifactHandle::parse(name).expect("a handle");
    let write = pin!(store.write_with_handle(handle, "application/pdf", b"bytes"));
    assert!(write.poll(&mut Context::from_waker(Waker::noop())).is_pending());
}

/// Starts a write and drops it while its file is still being flushed.
fn abandon_a_write(store: &mut Store, store_dir: &MemoryPrivateDir, name: &str) {
    let gate = store_dir.faults().hold_file_sync();
    poll_once_and_drop(store, name);
    assert!(gate.entered(), "the write was dropped inside its file sync");
    gate.release();
}

#[test]
fn a_write_dropped_before_its_file_landed_gives_its_room_back() {
    let (dir, session_dir) = session();
    let store_dir = seeded(&dir);
    let mut store = opened_for_one_artifact(&session_dir);

    abandon_a_write(&mut store, &store_dir, "artifact-1-aa.pdf");
    write_five_bytes(&mut store, "artifact-2-bb.pdf").expect("nothing landed, so the room is free");

    assert_eq!(store.quota().used_bytes(), 5);
    assert_eq!(store.quota().file_count(), 1);
    assert_eq!(store_dir.names(), ["artifact-2-bb.pdf"], "the leftover is swept");
}

#[test]
fn a_first_write_dropped_while_its_directory_is_made_gives_its_room_back() {
    // Making each of the two directories syncs its parent, and then both parents are synced again.
    for held in 1..=4 {
        let (dir, session_dir) = session();
        let mut store = opened_for_one_artifact(&session_dir);

        let gate = dir.faults().hold_dir_sync_at(held);
        poll_once_and_drop(&mut store, "artifact-1-aa.pdf");
        assert!(gate.entered(), "the write was dropped inside directory sync {held}");
        gate.release();
        assert_eq!(store.quota(), Quota::new(ONE_ARTIFACT), "directory sync {held}");

        write_five_bytes(&mut store, "artifact-2-bb.pdf").expect("nothing landed, so the room is free");
        assert_eq!(store.quota().used_bytes(), 5);
        assert_eq!(store.quota().file_count(), 1);
    }
}

#[test]
fn a_first_write_dropped_after_its_file_landed_stays_counted() {
    let (dir, session_dir) = session();
    let mut store = opened_for_one_artifact(&session_dir);

    // The four syncs that make the directories durable come before the one for the file's own name.
    let gate = dir.faults().hold_dir_sync_at(5);
    poll_once_and_drop(&mut store, "artifact-1-aa.pdf");
    assert!(gate.entered(), "the write was dropped after its rename");
    gate.release();

    assert_eq!(
        write_five_bytes(&mut store, "artifact-2-bb.pdf").expect_err("the landed file takes the room"),
        StoreError::Refused(ArtifactError::QuotaExceeded)
    );
    assert_eq!(store.quota().used_bytes(), 5);
    assert_eq!(store.quota().file_count(), 1);
}

#[test]
fn a_dropped_write_whose_file_landed_stays_counted() {
    let (dir, session_dir) = session();
    let store_dir = seeded(&dir);
    let mut store = opened_for_one_artifact(&session_dir);

    abandon_a_write(&mut store, &store_dir, "artifact-1-aa.pdf");
    // A host that carries an operation on after its future is dropped can still publish the file.
    store_dir.put_file("artifact-1-aa.pdf", *b"bytes", Mode::PRIVATE_FILE);

    assert_eq!(
        write_five_bytes(&mut store, "artifact-2-bb.pdf").expect_err("the landed file takes the room"),
        StoreError::Refused(ArtifactError::QuotaExceeded)
    );
    assert_eq!(store.quota().used_bytes(), 5);
    assert_eq!(store.quota().file_count(), 1);
}

#[test]
fn a_file_that_landed_without_being_synced_stays_counted() {
    let (dir, session_dir) = session();
    let store_dir = seeded(&dir);
    let mut store = opened_for_one_artifact(&session_dir);
    // The first write syncs both parents and then the store's own directory.
    store_dir.faults().fail_dir_sync_at(3);

    let failure = write_five_bytes(&mut store, "artifact-1-aa.pdf").expect_err("an unconfirmed rename");

    assert!(matches!(failure, StoreError::Durable(DurableError::Indeterminate(_))));
    assert!(store_dir.names().contains(&"artifact-1-aa.pdf".to_owned()));
    assert_eq!(store.quota().used_bytes(), 5);
    assert_eq!(store.quota().file_count(), 1);
}

#[test]
fn a_handle_the_store_does_not_hold_is_reported_as_missing() {
    let (_dir, session_dir) = session();
    let store = opened(&session_dir);
    let handle = ArtifactHandle::parse("artifact-9-cc.pdf").expect("a handle");

    assert!(!block_on(store.contains(&handle)).expect("a store that can be asked"));
    assert_eq!(
        block_on(store.read(&handle, 16)).expect_err("nothing goes by that name"),
        StoreError::NotFound
    );
}

#[test]
fn opening_the_store_of_a_session_that_fetches_nothing_makes_nothing() {
    let (dir, session_dir) = session();
    let store = opened(&session_dir);

    assert!(
        dir.names().is_empty(),
        "no fetch yet, so no directory: {:?}",
        dir.names()
    );
    assert_eq!(dir.faults().dir_syncs(), 0);
    assert_eq!(store.quota().file_count(), 0);
    let handle = ArtifactHandle::parse("artifact-0-ab07ab07ab07ab07.pdf").expect("a handle the store hands out");
    assert!(!block_on(store.contains(&handle)).expect("a store that can be asked"));
    assert!(matches!(block_on(store.read(&handle, 16)), Err(StoreError::NotFound)));
    assert!(dir.names().is_empty(), "asking for what is not there makes nothing");
}

#[test]
fn the_first_fetch_makes_the_directories_and_syncs_each_into_its_parent() {
    let (dir, session_dir) = session();
    let mut store = opened(&session_dir);
    let clock = FixedClock::new();
    let entropy = FixedEntropy::repeating([0xab, 0x07]);

    block_on(store.write(&clock, &entropy, "application/pdf", b"bytes")).expect("a write");

    assert_eq!(dir.names(), vec!["artifacts".to_owned()]);
    let artifacts = block_on(dir.stat_child(&leaf("artifacts")))
        .expect("a directory that can be asked")
        .expect("the first write made it");
    assert!(artifacts.is_private_dir());
    assert_eq!(
        dir.dir("artifacts").expect("the directory").names(),
        vec!["web-fetch".to_owned()]
    );
    let after_first = dir.faults().dir_syncs();
    assert!(
        after_first >= 3,
        "the session directory, the artifacts directory and the file's own directory are each synced: {after_first}"
    );

    block_on(store.write(&clock, &entropy, "application/pdf", b"more")).expect("a second write");
    assert_eq!(
        dir.faults().dir_syncs(),
        after_first + 1,
        "the second fetch only syncs the file it adds"
    );
}

#[test]
fn a_session_that_already_fetched_opens_onto_what_it_holds() {
    let (dir, session_dir) = session();
    seeded(&dir).put_file("artifact-1-aa.pdf", b"four".to_vec(), Mode::PRIVATE_FILE);

    let store = opened(&session_dir);

    assert_eq!(store.quota().file_count(), 1);
    assert_eq!(dir.faults().dir_syncs(), 0, "nothing is made, so nothing is synced");
}

#[test]
fn a_fetch_whose_directory_could_not_be_synced_gives_its_room_back_and_is_retried_durably() {
    let (dir, session_dir) = session();
    let mut store = opened(&session_dir);
    let clock = FixedClock::new();
    let entropy = FixedEntropy::repeating([0xab, 0x07]);

    dir.faults().fail_dir_sync_at(1);
    assert!(block_on(store.write(&clock, &entropy, "application/pdf", b"bytes")).is_err());
    assert_eq!(store.quota().file_count(), 0);
    assert_eq!(store.quota().used_bytes(), 0);

    let before_retry = dir.faults().dir_syncs();
    block_on(store.write(&clock, &entropy, "application/pdf", b"bytes")).expect("the retry goes through");
    assert!(
        dir.faults().dir_syncs() >= before_retry + 3,
        "the retry syncs both directories the failed creation left, and the file's own"
    );
}

#[test]
fn a_directory_a_crashed_creation_left_is_synced_into_its_parents_before_the_first_write() {
    let (dir, session_dir) = session();
    let artifacts = dir.put_isolated_dir("artifacts", Mode::PRIVATE_DIR);
    artifacts.put_dir("web-fetch", Mode::PRIVATE_DIR);
    let mut store = opened(&session_dir);
    let clock = FixedClock::new();
    let entropy = FixedEntropy::repeating([0xab, 0x07]);

    block_on(store.write(&clock, &entropy, "application/pdf", b"bytes")).expect("a write");

    assert_eq!(dir.faults().dir_syncs(), 1, "the name `artifacts` is synced");
    assert_eq!(
        artifacts.faults().dir_syncs(),
        2,
        "the name `web-fetch` is synced, then the file's own name"
    );

    block_on(store.write(&clock, &entropy, "application/pdf", b"more")).expect("a second write");
    assert_eq!(dir.faults().dir_syncs(), 1, "the parents are synced once");
    assert_eq!(artifacts.faults().dir_syncs(), 3);
}

#[test]
fn a_crash_that_left_only_the_parent_directory_still_has_its_name_synced() {
    let (dir, session_dir) = session();
    dir.put_isolated_dir("artifacts", Mode::PRIVATE_DIR);
    let mut store = opened(&session_dir);
    let clock = FixedClock::new();
    let entropy = FixedEntropy::repeating([0xab, 0x07]);

    block_on(store.write(&clock, &entropy, "application/pdf", b"bytes")).expect("a write");

    assert_eq!(dir.faults().dir_syncs(), 1, "the name `artifacts` is synced");
}

#[test]
fn a_reopened_store_that_cannot_sync_refuses_the_write_and_keeps_what_it_holds() {
    let (dir, session_dir) = session();
    let store_dir = seeded(&dir);
    store_dir.put_file("artifact-1-aa.pdf", b"four".to_vec(), Mode::PRIVATE_FILE);
    let mut store = opened(&session_dir);
    let clock = FixedClock::new();
    let entropy = FixedEntropy::repeating([0xab, 0x07]);

    dir.faults().fail_dir_sync_at(1);
    let failure = block_on(store.write(&clock, &entropy, "application/pdf", b"bytes"))
        .expect_err("a directory nobody could sync takes no write");

    assert!(matches!(failure, StoreError::Durable(_)));
    assert_eq!(
        store_dir.names(),
        vec!["artifact-1-aa.pdf".to_owned()],
        "nothing is written"
    );
    assert_eq!(store.quota().file_count(), 1);
    assert_eq!(store.quota().used_bytes(), 4);
    let held = ArtifactHandle::parse("artifact-1-aa.pdf").expect("a handle");
    assert_eq!(
        block_on(store.read(&held, 16)).expect("what was already there"),
        b"four"
    );
    block_on(store.write(&clock, &entropy, "application/pdf", b"bytes")).expect("the retry goes through");
}

#[test]
fn the_first_write_lands_in_the_directory_that_was_counted_at_open() {
    let (dir, session_dir) = session();
    let artifacts = dir.put_dir("artifacts", Mode::PRIVATE_DIR);
    let counted = artifacts.put_dir("web-fetch", Mode::PRIVATE_DIR);
    let mut store = opened(&session_dir);
    let replacement = artifacts.put_dir("web-fetch", Mode::PRIVATE_DIR);

    let artifact = block_on(store.write(
        &FixedClock::new(),
        &FixedEntropy::repeating([0xab]),
        "application/pdf",
        b"bytes",
    ))
    .expect("a write into the directory the store opened");

    assert_eq!(counted.names(), [artifact.handle.as_str()]);
    assert!(
        replacement.names().is_empty(),
        "nothing lands where nothing was counted"
    );
}

#[test]
fn a_handle_names_a_file_in_this_directory_and_nothing_else() {
    let handle = ArtifactHandle::parse("artifact-17-0011aabb.pdf").expect("a handle");
    assert_eq!(handle.as_str(), "artifact-17-0011aabb.pdf");
    assert_eq!(handle.to_string(), "artifact-17-0011aabb.pdf");

    for refused in [
        "",
        "report.pdf",
        "artifact-..-secret.pdf",
        "artifact-../secret.pdf",
        "artifact-1/2.pdf",
        "artifact-1 2.pdf",
        "artifact-1_2.pdf",
        "artifact-1.exe",
        "artifact-1",
        ".artifact-1.pdf",
    ] {
        assert_eq!(
            ArtifactHandle::parse(refused),
            Err(ArtifactError::InvalidHandle),
            "{refused}"
        );
    }

    let longest = format!("artifact-{}.pdf", "a".repeat(160 - "artifact-.pdf".len()));
    assert_eq!(longest.len(), 160);
    assert!(ArtifactHandle::parse(&longest).is_ok());
    assert_eq!(
        ArtifactHandle::parse(&format!("{longest}x")),
        Err(ArtifactError::InvalidHandle)
    );
}

#[test]
fn every_extension_the_store_writes_is_one_it_reads_back() {
    for extension in ALLOWED_EXTENSIONS {
        let handle = format!("artifact-1{extension}");
        assert!(ArtifactHandle::parse(&handle).is_ok(), "{handle}");
        assert!(has_allowed_extension(&handle));
    }
    assert!(!has_allowed_extension("artifact-1.exe"));
}

#[test]
fn a_fresh_handle_carries_the_moment_and_the_randomness_it_was_given() {
    let handle = ArtifactHandle::compose(1_700_000_000_123_456_789, [0, 1, 0x0f, 0xa0, 255, 16, 32, 48], "png")
        .expect("a handle");
    assert_eq!(handle.as_str(), "artifact-1700000000123456789-00010fa0ff102030.png");

    let earlier = ArtifactHandle::compose(-1, [0; 8], "bin").expect("a handle");
    assert_eq!(earlier.as_str(), "artifact--1-0000000000000000.bin");

    assert_eq!(
        ArtifactHandle::compose(1, [0; 8], "exe"),
        Err(ArtifactError::InvalidHandle)
    );
}

#[test]
fn a_content_type_says_what_the_file_is_called_whatever_else_it_says() {
    for (header, extension) in [
        ("application/pdf", "pdf"),
        ("APPLICATION/PDF", "pdf"),
        ("  application/pdf ; charset=utf-8", "pdf"),
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("image/gif", "gif"),
        ("image/webp", "webp"),
        ("image/svg+xml", "svg"),
        ("application/zip", "zip"),
        ("text/html", "bin"),
        ("", "bin"),
        ("application/pdtrogonai", "bin"),
    ] {
        assert_eq!(extension_for_mime(header), extension, "{header}");
    }
}

#[test]
fn a_content_type_nobody_said_is_bytes() {
    assert_eq!(normalized_mime("IMAGE/PNG"), "image/png");
    assert_eq!(normalized_mime("image/png; charset=utf-8"), "image/png");
    assert_eq!(normalized_mime("  \timage/png\r\n"), "image/png");
    assert_eq!(normalized_mime(""), "application/octet-stream");
    assert_eq!(normalized_mime("   "), "application/octet-stream");
    assert_eq!(normalized_mime("; charset=utf-8"), "application/octet-stream");
}

#[test]
fn a_write_that_was_interrupted_is_not_an_artifact() {
    assert!(is_temp_name(".artifact-1.pdf"));
    assert!(is_temp_name("artifact-1.pdf.tmp.1700000000"));
    assert!(!is_temp_name("artifact-1.pdf"));
    assert!(!is_temp_name("artifact-tmp.pdf"));
}

#[test]
fn room_is_claimed_before_the_write_and_given_back_if_it_fails() {
    let mut quota = Quota::new(Limits {
        max_bytes: 100,
        max_files: 2,
    });

    quota.reserve(60).expect("room for the first");
    assert_eq!(quota.used_bytes(), 60);
    assert_eq!(quota.file_count(), 1);

    assert_eq!(quota.reserve(41), Err(ArtifactError::QuotaExceeded));
    assert_eq!(quota.used_bytes(), 60);
    assert_eq!(quota.file_count(), 1);

    quota.reserve(40).expect("room for the second");
    assert_eq!(quota.reserve(0), Err(ArtifactError::FileCapExceeded));

    quota.rollback(40);
    assert_eq!(quota.used_bytes(), 60);
    assert_eq!(quota.file_count(), 1);

    quota.rollback(1000);
    assert_eq!(quota.used_bytes(), 0);
    assert_eq!(quota.file_count(), 0);
    quota.rollback(1);
    assert_eq!(quota.file_count(), 0);
}

#[test]
fn a_store_that_holds_nothing_holds_the_default_ceiling() {
    let quota = Quota::default();
    assert_eq!(quota.used_bytes(), 0);
    assert_eq!(quota.file_count(), 0);
    assert_eq!(
        Limits::default(),
        Limits {
            max_bytes: DEFAULT_MAX_BYTES,
            max_files: DEFAULT_MAX_FILES,
        }
    );
    assert_eq!(RELATIVE_DIR, "artifacts/web-fetch");
    assert_eq!(RetentionScope::default().as_str(), "session");
}

#[test]
fn a_total_that_would_not_fit_the_machine_is_not_a_total() {
    assert_eq!(checked_add(1, 2), Some(3));
    assert_eq!(checked_add(usize::MAX, 0), Some(usize::MAX));
    assert_eq!(checked_add(usize::MAX, 1), None);
    assert_eq!(checked_add(0, u64::MAX), usize::try_from(u64::MAX).ok());
}

fn leaf(name: &str) -> trogonai_harness_host::private_state::LeafName {
    trogonai_harness_host::private_state::LeafName::new(name).expect("a test name is a leaf name")
}
