use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use futures_executor::block_on;

use super::memory::MemoryPrivateDir;
use super::*;

const HOUR: Duration = Duration::from_secs(60 * 60);

/// Time that only moves when somebody waits for it.
struct FakeTime {
    elapsed: Mutex<Duration>,
    sleeps: AtomicU32,
    wall_clock_runs_backwards: bool,
    cancel_after: Option<(u32, CancelToken)>,
}

impl FakeTime {
    fn new() -> Self {
        Self {
            elapsed: Mutex::new(Duration::ZERO),
            sleeps: AtomicU32::new(0),
            wall_clock_runs_backwards: false,
            cancel_after: None,
        }
    }

    fn cancelling_after(sleeps: u32, cancel: &CancelToken) -> Self {
        Self {
            cancel_after: Some((sleeps, cancel.clone())),
            ..Self::new()
        }
    }

    fn with_a_wall_clock_that_runs_backwards() -> Self {
        Self {
            wall_clock_runs_backwards: true,
            ..Self::new()
        }
    }

    fn sleeps(&self) -> u32 {
        self.sleeps.load(Ordering::Acquire)
    }
}

impl Clock for FakeTime {
    fn now(&self) -> SystemTime {
        let elapsed = self.elapsed();
        if self.wall_clock_runs_backwards {
            SystemTime::UNIX_EPOCH + HOUR - elapsed
        } else {
            SystemTime::UNIX_EPOCH + HOUR + elapsed
        }
    }

    fn elapsed(&self) -> Duration {
        *self.elapsed.lock().expect("no test panics while holding this")
    }
}

#[async_trait]
impl Timer for FakeTime {
    async fn sleep(&self, duration: Duration) {
        *self.elapsed.lock().expect("no test panics while holding this") += duration;
        let slept = self.sleeps.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some((after, cancel)) = &self.cancel_after
            && slept >= *after
        {
            cancel.cancel();
        }
    }
}

fn leaf(name: &str) -> LeafName {
    LeafName::new(name).expect("a name that names one entry")
}

#[test]
fn a_path_is_never_accepted_where_a_name_is_required() {
    for refused in ["", ".", "..", "a/b", "..\\b", "/etc/passwd"] {
        assert_eq!(
            LeafName::new(refused),
            Err(UnsafeLeafNameError(refused.to_owned())),
            "`{refused}` reaches past the directory it was resolved in",
        );
    }
    assert_eq!(leaf("auth.json").as_str(), "auth.json");
    assert_eq!(leaf(".hidden").as_str(), ".hidden");
}

#[test]
fn a_replaced_file_is_readable_only_by_its_owner() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    block_on(store.replace(&leaf("auth.json"), b"{\"token\":\"secret\"}")).expect("a writable directory");

    assert_eq!(dir.read("auth.json").as_deref(), Some(&b"{\"token\":\"secret\"}"[..]));
    assert_eq!(dir.mode_of("auth.json"), Some(Mode::PRIVATE_FILE));
    assert_eq!(
        dir.names(),
        vec!["auth.json".to_owned()],
        "the temporary file is not left behind",
    );
}

#[test]
fn a_failure_before_the_rename_leaves_the_old_contents_exactly_as_they_were() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("auth.json", &b"old"[..], Mode::PRIVATE_FILE);
    dir.faults().fail_file_sync();
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    let refused = block_on(store.replace(&leaf("auth.json"), b"new"));

    assert!(
        matches!(refused, Err(DurableError::NotWritten(_))),
        "the caller has to know the old contents are still the live ones, got {refused:?}",
    );
    assert_eq!(dir.read("auth.json").as_deref(), Some(&b"old"[..]));
    assert_eq!(dir.names(), vec!["auth.json".to_owned()]);
}

#[test]
fn a_replacement_that_reached_the_name_but_not_the_disk_is_indeterminate() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("auth.json", &b"old"[..], Mode::PRIVATE_FILE);
    dir.faults().fail_dir_sync();
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    let reported = block_on(store.replace(&leaf("auth.json"), b"new"));

    assert!(
        matches!(reported, Err(DurableError::Indeterminate(_))),
        "the rename already happened, so this is not a failure to write, got {reported:?}",
    );
    assert_eq!(
        dir.read("auth.json").as_deref(),
        Some(&b"new"[..]),
        "a reader sees the new contents whether or not they survive a crash",
    );
}

#[test]
fn a_symlink_where_private_state_belongs_is_never_written_through() {
    let dir = MemoryPrivateDir::new();
    dir.put_symlink("auth.json");
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    assert_eq!(
        block_on(store.replace(&leaf("auth.json"), b"secret")),
        Err(DurableError::PathUnsafe),
        "following it would write the token wherever the link points",
    );
    assert_eq!(dir.read("auth.json"), None);
}

#[test]
fn a_file_something_else_also_has_a_name_for_is_not_private_state() {
    let dir = MemoryPrivateDir::new();
    dir.put_linked_file("auth.json", &b"old"[..], Mode::PRIVATE_FILE, 2);
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    assert_eq!(
        block_on(store.replace(&leaf("auth.json"), b"new")),
        Err(DurableError::PathUnsafe),
        "the second name belongs to somebody who is not the owner of this one",
    );
}

#[test]
fn a_directory_is_not_mistaken_for_a_file_to_replace() {
    let dir = MemoryPrivateDir::new();
    dir.put_dir("auth.json", Mode::PRIVATE_DIR);
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    assert_eq!(
        block_on(store.replace(&leaf("auth.json"), b"new")),
        Err(DurableError::PathUnsafe),
    );
}

#[test]
fn a_file_nobody_can_write_is_refused_before_anything_is_written() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("auth.json", &b"old"[..], Mode::new(0o400));
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    assert_eq!(
        block_on(store.replace(&leaf("auth.json"), b"new")),
        Err(DurableError::AccessDenied),
    );
    assert_eq!(
        dir.names(),
        vec!["auth.json".to_owned()],
        "nothing is created for a replacement that cannot finish",
    );
}

#[test]
fn a_directory_found_open_to_everyone_is_closed_before_it_is_used() {
    let dir = MemoryPrivateDir::new();
    dir.put_dir("sessions", Mode::new(0o755));
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    let sessions = block_on(store.child(&leaf("sessions"))).expect("an existing directory");

    let stat = block_on(sessions.handle().stat()).expect("a directory that is there");
    assert_eq!(stat.mode, Mode::PRIVATE_DIR);
    assert!(stat.is_private_dir());
}

#[test]
fn a_missing_directory_is_created_private_rather_than_reported_missing() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    let sessions = block_on(store.child(&leaf("sessions"))).expect("a writable directory");

    assert_eq!(dir.names(), vec!["sessions".to_owned()]);
    let stat = block_on(sessions.handle().stat()).expect("the directory just created");
    assert_eq!(stat.mode, Mode::PRIVATE_DIR);
}

#[test]
fn a_symlinked_directory_is_refused_rather_than_entered() {
    let dir = MemoryPrivateDir::new();
    dir.put_symlink("sessions");
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    assert_eq!(
        block_on(store.child(&leaf("sessions"))).err(),
        Some(DurableError::PathUnsafe),
    );
}

#[test]
fn a_lock_nobody_holds_is_taken_without_waiting() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    let time = FakeTime::new();

    let held = block_on(store.lock(
        &leaf("sessions.lock"),
        Duration::from_millis(50),
        &time,
        &time,
        &CancelToken::new(),
    ))
    .expect("a lock nobody else wants");

    assert_eq!(time.sleeps(), 0);
    assert_eq!(dir.mode_of("sessions.lock"), Some(Mode::PRIVATE_FILE));
    drop(held);
}

#[test]
fn a_reader_that_must_not_create_state_is_told_there_is_no_lock_file() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    let time = FakeTime::new();

    let held = block_on(store.lock_existing(
        &leaf("usage.lock"),
        Duration::from_millis(50),
        &time,
        &time,
        &CancelToken::new(),
    ))
    .expect("asking is not itself a failure");

    assert!(held.is_none());
    assert!(dir.names().is_empty(), "asking created nothing");
}

#[test]
fn a_lock_file_that_is_already_there_is_locked_without_being_created() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("usage.lock", Vec::new(), Mode::PRIVATE_FILE);
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    let time = FakeTime::new();

    let held = block_on(store.lock_existing(
        &leaf("usage.lock"),
        Duration::from_millis(50),
        &time,
        &time,
        &CancelToken::new(),
    ))
    .expect("a lock nobody else wants");

    assert!(held.is_some());
    assert_eq!(time.sleeps(), 0);
}

#[test]
fn a_lock_file_anybody_could_have_written_is_not_locked() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("usage.lock", Vec::new(), Mode::new(0o644));
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    let time = FakeTime::new();

    let refused = block_on(store.lock_existing(
        &leaf("usage.lock"),
        Duration::from_millis(50),
        &time,
        &time,
        &CancelToken::new(),
    ))
    .expect_err("a lock on a file anybody may write locks nothing");

    assert_eq!(refused, LockError::Unavailable(DurableError::PermissionsUnsupported));
}

#[test]
fn a_released_lock_is_free_for_the_next_caller() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    let time = FakeTime::new();
    let name = leaf("sessions.lock");
    let wait = Duration::from_millis(50);

    let held = block_on(store.lock(&name, wait, &time, &time, &CancelToken::new())).expect("a lock nobody else wants");
    held.release();

    block_on(store.lock(&name, wait, &time, &time, &CancelToken::new())).expect("the lock the last caller let go of");
}

#[test]
fn a_lock_somebody_else_holds_is_given_up_on_only_after_the_whole_wait() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("sessions.lock", Vec::new(), Mode::PRIVATE_FILE);
    dir.hold_lock("sessions.lock");
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    let time = FakeTime::new();

    let refused = block_on(store.lock(
        &leaf("sessions.lock"),
        Duration::from_millis(50),
        &time,
        &time,
        &CancelToken::new(),
    ));

    assert_eq!(refused.err(), Some(LockError::Busy));
    assert_eq!(time.sleeps(), 5, "the holder is given every chance to finish");
    assert_eq!(time.elapsed(), Duration::from_millis(50));
}

#[test]
fn a_lock_the_holder_let_go_of_is_free_for_the_next_caller() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("sessions.lock", Vec::new(), Mode::PRIVATE_FILE);
    dir.hold_lock("sessions.lock");
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    let time = FakeTime::new();

    dir.release_lock("sessions.lock");
    let taken = block_on(store.lock(
        &leaf("sessions.lock"),
        Duration::from_millis(50),
        &time,
        &time,
        &CancelToken::new(),
    ));

    assert!(taken.is_ok(), "nobody holds it any more");
    assert_eq!(time.sleeps(), 0, "a released lock is taken outright, not waited for");
}

#[test]
fn the_directory_read_back_is_the_one_the_code_under_test_opened() {
    let home = MemoryPrivateDir::new();

    let opened =
        block_on(home.open_or_create_child_dir(&leaf("sessions"), Mode::PRIVATE_DIR)).expect("a directory to make");
    assert!(opened.was_created());
    let made = opened.into_handle();
    block_on(made.open_or_create_child_file(&leaf("marker"), Mode::PRIVATE_FILE)).expect("a file to put in it");
    let read_back = home.dir("sessions").expect("the directory just made");

    assert_eq!(
        read_back.names(),
        vec!["marker".to_owned()],
        "reading a directory back does not replace it"
    );
    assert_eq!(
        home.put_dir("sessions", Mode::PRIVATE_DIR).names(),
        Vec::<String>::new(),
        "and putting one there would have, which is why the reader exists"
    );
}

#[test]
fn a_cancelled_caller_stops_waiting_for_the_lock_between_attempts() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("sessions.lock", Vec::new(), Mode::PRIVATE_FILE);
    dir.hold_lock("sessions.lock");
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    let cancel = CancelToken::new();
    let time = FakeTime::cancelling_after(1, &cancel);

    let stopped = block_on(store.lock(&leaf("sessions.lock"), Duration::from_secs(60), &time, &time, &cancel));

    assert_eq!(stopped.err(), Some(LockError::Cancelled));
    assert_eq!(
        time.elapsed(),
        Duration::from_millis(10),
        "a cancel is noticed at the next attempt, not at the deadline",
    );
}

#[test]
fn a_host_without_locks_never_pretends_the_lock_was_taken() {
    let dir = MemoryPrivateDir::new();
    dir.faults().refuse_locks();
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    let time = FakeTime::new();

    let refused = block_on(store.lock(
        &leaf("sessions.lock"),
        Duration::from_millis(50),
        &time,
        &time,
        &CancelToken::new(),
    ));

    assert_eq!(refused.err(), Some(LockError::Unsupported));
}

#[test]
fn the_wait_for_a_lock_ends_even_when_the_wall_clock_runs_backwards() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("sessions.lock", Vec::new(), Mode::PRIVATE_FILE);
    dir.hold_lock("sessions.lock");
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    let time = FakeTime::with_a_wall_clock_that_runs_backwards();
    let started_at = time.now();

    let refused = block_on(store.lock(
        &leaf("sessions.lock"),
        Duration::from_millis(50),
        &time,
        &time,
        &CancelToken::new(),
    ));

    assert!(
        time.now() < started_at,
        "the wall clock has to move the wrong way for this test to mean anything",
    );
    assert_eq!(
        refused.err(),
        Some(LockError::Busy),
        "a deadline read off the wall clock would never arrive here",
    );
    assert_eq!(time.sleeps(), 5);
}

#[test]
fn reading_what_is_not_there_reports_nothing_rather_than_creating_it() {
    let dir = MemoryPrivateDir::new();
    dir.put_symlink("planted");

    assert!(
        block_on(dir.open_child_dir(&leaf("sessions")))
            .expect("the directory is open")
            .is_none()
    );
    assert!(
        block_on(dir.open_child_file(&leaf("api-key")))
            .expect("the directory is open")
            .is_none()
    );
    assert_eq!(
        block_on(dir.open_child_file(&leaf("planted"))).err(),
        Some(HostFailureError::Symlink),
        "a link where a file was expected was followed",
    );
    assert_eq!(
        dir.names(),
        vec!["planted".to_owned()],
        "a read made something that was not there",
    );
}

#[test]
fn a_file_that_cannot_be_read_is_not_a_file_that_is_absent() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("api-key", b"stored".to_vec(), Mode::PRIVATE_FILE);
    let file = block_on(dir.open_child_file(&leaf("api-key")))
        .expect("the directory is open")
        .expect("the file is there");

    assert_eq!(
        block_on(file.read_all(b"stored".len())).expect("the whole file fits"),
        b"stored",
    );
    assert_eq!(
        block_on(file.read_all(b"stored".len() - 1)).err(),
        Some(HostFailureError::TooLarge),
        "a file longer than the limit was truncated instead of refused",
    );

    dir.faults().fail_reads();
    assert!(
        block_on(file.read_all(64)).is_err(),
        "a file that is there and unreadable read as though it were empty",
    );
}

#[test]
fn a_directory_lists_the_names_it_holds() {
    let home = MemoryPrivateDir::new();
    block_on(home.open_or_create_child_file(&leaf("settings.json"), Mode::PRIVATE_FILE))
        .expect("a file can be created");
    block_on(home.open_or_create_child_dir(&leaf("backups"), Mode::PRIVATE_DIR)).expect("a directory can be created");

    let mut names = block_on(home.children()).expect("a directory can be listed");
    names.sort();

    assert_eq!(
        names.iter().map(LeafName::as_str).collect::<Vec<_>>(),
        ["backups", "settings.json"]
    );
}

#[test]
fn a_directory_nobody_has_written_to_lists_nothing() {
    let home = MemoryPrivateDir::new();

    assert!(block_on(home.children()).expect("a directory can be listed").is_empty());
}

#[test]
fn a_listing_names_what_is_in_this_directory_and_not_what_is_under_it() {
    let home = MemoryPrivateDir::new();
    let Opened::Created(backups) = block_on(home.open_or_create_child_dir(&leaf("backups"), Mode::PRIVATE_DIR))
        .expect("a directory can be created")
    else {
        panic!("the directory was not there to begin with");
    };
    block_on(backups.open_or_create_child_file(&leaf("settings.json.pre"), Mode::PRIVATE_FILE))
        .expect("a file can be created");

    let names = block_on(home.children()).expect("a directory can be listed");

    assert_eq!(names.iter().map(LeafName::as_str).collect::<Vec<_>>(), ["backups"]);
}

#[test]
fn a_file_replaced_rather_than_written_into_is_a_different_entry() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    block_on(store.replace(&leaf("state.json"), b"first")).expect("the directory takes it");
    let before = block_on(dir.stat_child(&leaf("state.json")))
        .expect("the directory is open")
        .expect("the file is there");

    block_on(store.replace(&leaf("state.json"), b"second")).expect("the directory takes it");
    let after = block_on(dir.stat_child(&leaf("state.json")))
        .expect("the directory is open")
        .expect("the file is there");

    assert_ne!(before.inode, after.inode);
    assert!(after.modified_ns > before.modified_ns);
}

#[test]
fn writing_into_a_file_keeps_it_the_same_entry_and_moves_its_moment() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("state.json", b"first".to_vec(), Mode::PRIVATE_FILE);
    let before = block_on(dir.stat_child(&leaf("state.json")))
        .expect("the directory is open")
        .expect("the file is there");

    let mut file = block_on(dir.open_child_file(&leaf("state.json")))
        .expect("the directory is open")
        .expect("the file is there");
    block_on(file.write_all(b"second")).expect("the file is open for writing");
    let after = block_on(file.stat()).expect("the file is open");

    assert_eq!(before.inode, after.inode);
    assert!(after.modified_ns > before.modified_ns);
    assert_eq!(after.size, b"second".len() as u64);
}

#[test]
fn a_permission_change_moves_only_the_moment_that_is_about_the_file_itself() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("state.json", b"first".to_vec(), Mode::new(0o644));
    let file = block_on(dir.open_child_file(&leaf("state.json")))
        .expect("the directory is open")
        .expect("the file is there");
    let before = block_on(file.stat()).expect("the file is open");

    block_on(file.set_permissions(Mode::PRIVATE_FILE)).expect("permissions can be set");
    let after = block_on(file.stat()).expect("the file is open");

    assert_eq!(before.modified_ns, after.modified_ns);
    assert!(after.changed_ns > before.changed_ns);
}

#[test]
fn a_window_of_a_file_is_read_without_reading_what_is_before_it() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("log", b"0123456789".to_vec(), Mode::PRIVATE_FILE);
    let file = block_on(dir.open_child_file(&leaf("log")))
        .expect("the directory is open")
        .expect("the file is there");

    assert_eq!(block_on(file.read_range(3, 4)).expect("a window"), b"3456");
    assert_eq!(block_on(file.read_range(8, 100)).expect("a window past the end"), b"89");
    assert!(
        block_on(file.read_range(50, 4))
            .expect("an offset past the end")
            .is_empty()
    );
}

#[test]
fn a_record_written_where_the_last_one_ended_leaves_what_is_before_it_alone() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("ledger", b"first\n".to_vec(), Mode::PRIVATE_FILE);
    let mut file = block_on(dir.open_or_create_child_file(&leaf("ledger"), Mode::PRIVATE_FILE))
        .expect("the directory is open")
        .into_handle();

    block_on(file.write_at(6, b"second\n")).expect("a record can be appended");

    assert_eq!(dir.read("ledger").as_deref(), Some(&b"first\nsecond\n"[..]));
}

#[test]
fn a_write_past_the_end_grows_the_file_to_reach_it() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("ledger", b"ab".to_vec(), Mode::PRIVATE_FILE);
    let mut file = block_on(dir.open_or_create_child_file(&leaf("ledger"), Mode::PRIVATE_FILE))
        .expect("the directory is open")
        .into_handle();

    block_on(file.write_at(4, b"cd")).expect("a file can be grown");

    assert_eq!(dir.read("ledger").as_deref(), Some(&b"ab\0\0cd"[..]));
}

#[test]
fn two_entries_of_one_store_are_told_apart_by_number_and_not_by_store() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("first", b"a".to_vec(), Mode::PRIVATE_FILE);
    dir.put_file("second", b"b".to_vec(), Mode::PRIVATE_FILE);

    let first = block_on(dir.stat_child(&leaf("first")))
        .expect("the directory is open")
        .expect("the entry is there");
    let second = block_on(dir.stat_child(&leaf("second")))
        .expect("the directory is open")
        .expect("the entry is there");

    assert_ne!(first.inode, second.inode);
    assert_eq!(first.device, second.device);
}

#[test]
fn an_entry_of_one_store_is_not_the_entry_of_another_that_shares_its_number() {
    let one = MemoryPrivateDir::new();
    let other = MemoryPrivateDir::new();
    one.put_file("ledger", b"a".to_vec(), Mode::PRIVATE_FILE);
    other.put_file("ledger", b"b".to_vec(), Mode::PRIVATE_FILE);

    let here = block_on(one.stat_child(&leaf("ledger")))
        .expect("the directory is open")
        .expect("the entry is there");
    let there = block_on(other.stat_child(&leaf("ledger")))
        .expect("the directory is open")
        .expect("the entry is there");

    assert_eq!(here.inode, there.inode);
    assert_ne!(here.device, there.device);
}

#[test]
fn a_directory_made_under_a_store_stays_in_that_store() {
    let dir = MemoryPrivateDir::new();
    let child = dir.put_dir("sessions", Mode::PRIVATE_DIR);
    child.put_file("ledger", b"a".to_vec(), Mode::PRIVATE_FILE);

    let root = block_on(dir.stat()).expect("the directory is open");
    let under = block_on(child.stat_child(&leaf("ledger")))
        .expect("the directory is open")
        .expect("the entry is there");

    assert_eq!(root.device, under.device);
}

fn child_dir(parent: &dyn PrivateDirHandle, name: &str) -> Arc<dyn PrivateDirHandle> {
    block_on(parent.open_or_create_child_dir(&leaf(name), Mode::PRIVATE_DIR))
        .expect("a writable directory")
        .into_handle()
}

fn write_file(parent: &dyn PrivateDirHandle, name: &str) {
    block_on(parent.open_or_create_child_file(&leaf(name), Mode::PRIVATE_FILE)).expect("a writable directory");
}

#[test]
fn a_staged_directory_is_moved_whole_into_the_place_it_belongs() {
    let root = MemoryPrivateDir::new();
    let staging = child_dir(root.as_ref(), "staging");
    write_file(staging.as_ref(), "record.json");

    block_on(staging.rename_child_into(&leaf("record.json"), root.as_ref(), &leaf("record.json")))
        .expect("both directories are this host's");

    assert!(
        block_on(staging.stat_child(&leaf("record.json")))
            .expect("a readable directory")
            .is_none()
    );
    assert!(
        block_on(root.stat_child(&leaf("record.json")))
            .expect("a readable directory")
            .is_some()
    );
}

#[test]
fn a_name_already_taken_refuses_an_exclusive_rename_rather_than_replacing_it() {
    let root = MemoryPrivateDir::new();
    child_dir(root.as_ref(), "s1");
    let staging = child_dir(root.as_ref(), "creating+a");
    write_file(staging.as_ref(), "events.jsonl");

    let failure =
        block_on(root.rename_child_exclusive(&leaf("creating+a"), &leaf("s1"))).expect_err("the name is already taken");

    assert_eq!(failure, HostFailureError::AlreadyExists);
    assert!(
        block_on(root.stat_child(&leaf("creating+a")))
            .expect("a readable directory")
            .is_some(),
        "a refused rename leaves the staged directory where it was"
    );
}

#[test]
fn moving_a_name_that_is_not_there_finds_nothing_to_move() {
    let root = MemoryPrivateDir::new();
    let staging = child_dir(root.as_ref(), "staging");

    let failure = block_on(staging.rename_child_into(&leaf("gone"), root.as_ref(), &leaf("gone")))
        .expect_err("nothing is there to move");

    assert_eq!(failure, HostFailureError::NotFound);
}

#[test]
fn everything_under_an_abandoned_directory_goes_with_it() {
    let root = MemoryPrivateDir::new();
    let abandoned = child_dir(root.as_ref(), "abandoned");
    write_file(abandoned.as_ref(), "record.json");
    let deeper = child_dir(abandoned.as_ref(), "images");
    write_file(deeper.as_ref(), "shot.png");

    block_on(root.remove_child_tree(&leaf("abandoned"))).expect("a writable directory");

    assert!(
        block_on(root.stat_child(&leaf("abandoned")))
            .expect("a readable directory")
            .is_none()
    );
}

#[test]
fn a_directory_that_was_already_removed_is_not_removed_again() {
    let root = MemoryPrivateDir::new();

    block_on(root.remove_child_tree(&leaf("never-there"))).expect("nothing to remove");
}
