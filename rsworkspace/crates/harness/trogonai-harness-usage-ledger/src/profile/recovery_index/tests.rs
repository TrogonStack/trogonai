use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::report::Completeness;
use crate::report::UsageTokens;
use crate::session::usage::Sequence;
use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::GenerationCost;

const A_MOMENT: i64 = 1_700_000_000_000;

fn home() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    (Arc::clone(&dir), PrivateStore::new(dir))
}

fn with_recovery_dir() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let (dir, store) = home();
    let profile = dir.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    let recovery = profile.put_dir(Profile::USAGE_RECOVERY_DIR, Mode::PRIVATE_DIR);
    (recovery, store)
}

fn id(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id spelled this way is one")
}

fn index(home: &PrivateStore) -> UsageRecoveryIndex {
    block_on(UsageRecoveryIndex::open(home))
        .expect("an index trogonai can read")
        .expect("an index that is there")
}

#[test]
fn a_machine_that_has_never_owed_anything_has_no_index() {
    let (_dir, store) = home();
    let opened = block_on(UsageRecoveryIndex::open(&store)).expect("an index trogonai can read");
    assert!(opened.is_none());
}

#[test]
fn asking_whether_anything_is_owed_writes_nothing() {
    let (dir, store) = home();
    let _ = block_on(UsageRecoveryIndex::open(&store)).expect("an index trogonai can read");
    assert!(dir.names().is_empty());
}

#[test]
fn a_marked_session_reads_back_as_the_moment_it_was_marked() {
    let (_recovery, store) = with_recovery_dir();
    let index = index(&store);

    block_on(index.mark(&id("session-one"), UnixMillis::new(A_MOMENT), MarkDemand::Replace))
        .expect("a marker trogonai can write");

    let read = block_on(index.marker(&id("session-one")))
        .expect("a marker trogonai can read")
        .expect("a marker that is there");
    assert_eq!(read.protected_updated_at, UnixMillis::new(A_MOMENT));
}

#[test]
fn a_session_already_marked_is_not_marked_over_when_it_was_only_a_reminder() {
    let (_recovery, store) = with_recovery_dir();
    let index = index(&store);
    let session = id("session-one");

    block_on(index.mark(&session, UnixMillis::new(A_MOMENT), MarkDemand::Replace))
        .expect("a marker trogonai can write");
    block_on(index.mark(&session, UnixMillis::new(A_MOMENT + 1), MarkDemand::OnlyIfUnmarked))
        .expect("a marker trogonai can write");

    let read = block_on(index.marker(&session))
        .expect("a marker trogonai can read")
        .expect("a marker that is there");
    assert_eq!(read.protected_updated_at, UnixMillis::new(A_MOMENT));
}

#[test]
fn a_session_settled_is_no_longer_owed() {
    let (recovery, store) = with_recovery_dir();
    let index = index(&store);
    let session = id("session-one");

    block_on(index.mark(&session, UnixMillis::new(A_MOMENT), MarkDemand::Replace))
        .expect("a marker trogonai can write");
    block_on(index.clear(&session)).expect("a marker trogonai can clear");

    assert!(
        block_on(index.marker(&session))
            .expect("a marker trogonai can read")
            .is_none()
    );
    assert!(recovery.names().is_empty());
}

#[test]
fn clearing_a_session_that_owes_nothing_is_not_a_failure() {
    let (_recovery, store) = with_recovery_dir();
    let index = index(&store);
    block_on(index.clear(&id("session-one"))).expect("a session that owes nothing is clear");
}

#[test]
fn everything_owed_is_listed_in_one_order_whatever_order_it_was_written() {
    let (_recovery, store) = with_recovery_dir();
    let index = index(&store);

    for name in ["session-c", "session-a", "session-b"] {
        block_on(index.mark(&id(name), UnixMillis::new(A_MOMENT), MarkDemand::Replace))
            .expect("a marker trogonai can write");
    }

    let listed = block_on(index.list()).expect("an index trogonai can read");
    let names: Vec<&str> = listed.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(names, ["session-a", "session-b", "session-c"]);
}

#[test]
fn an_index_holding_something_trogonai_did_not_write_is_refused_whole() {
    let (recovery, store) = with_recovery_dir();
    let index = index(&store);
    block_on(index.mark(&id("session-one"), UnixMillis::new(A_MOMENT), MarkDemand::Replace))
        .expect("a marker trogonai can write");
    recovery.put_file("session-two", "not a marker\n", Mode::PRIVATE_FILE);

    let refused = block_on(index.list()).expect_err("an index trogonai did not write");
    assert_eq!(refused, UsageRecoveryIndexError::Invalid);
}

#[test]
fn a_marker_anyone_could_read_is_not_one_trogonai_wrote() {
    let (recovery, store) = with_recovery_dir();
    let index = index(&store);
    recovery.put_file("session-one", "v1 1\n", Mode::PRIVATE_DIR);

    let refused = block_on(index.marker(&id("session-one"))).expect_err("a readable marker");
    assert_eq!(refused, UsageRecoveryIndexError::Invalid);
}

#[test]
fn a_marker_spelled_any_other_way_is_not_a_marker() {
    for bad in [
        "1700000000000\n",
        "v1 1700000000000",
        "v2 1700000000000\n",
        "v1 \n",
        "v1 nope\n",
        "v1 -1\n",
    ] {
        assert_eq!(
            UsageRecoveryMarker::parse(bad.as_bytes()),
            Err(UsageRecoveryIndexError::Invalid),
            "{bad:?} is not a marker",
        );
    }
}

#[test]
fn a_marker_reads_back_as_the_marker_that_was_written() {
    let written = UsageRecoveryMarker {
        protected_updated_at: UnixMillis::new(A_MOMENT),
    };
    assert_eq!(UsageRecoveryMarker::parse(written.encode().as_bytes()), Ok(written));
}

#[test]
fn a_machine_with_a_profile_and_nothing_owed_yet_gets_an_index_to_write_into() {
    let (dir, store) = home();
    dir.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);

    let index = block_on(UsageRecoveryIndex::open_or_create(&store)).expect("an index trogonai can bring into being");
    block_on(index.mark(&id("session-one"), UnixMillis::new(A_MOMENT), MarkDemand::Replace))
        .expect("a marker trogonai can write");

    let listed = block_on(index.list()).expect("an index trogonai can read");
    assert_eq!(listed.len(), 1);
}

#[test]
fn a_machine_with_no_profile_has_nowhere_to_record_what_it_owes() {
    let (_dir, store) = home();
    let refused = block_on(UsageRecoveryIndex::open_or_create(&store)).expect_err("a machine with no profile");
    assert_eq!(refused, UsageRecoveryIndexError::ProfileMissing);
}

fn settled() -> Snapshot {
    Snapshot {
        billing: Completeness::Complete,
        api_duration_complete: true,
        wall_duration_complete: true,
        code_complete: true,
        next_sequence: Sequence::FIRST,
        settled_through_sequence: 0,
        api_duration: Duration::ZERO,
        wall_duration: Duration::ZERO,
        cost: GenerationCost::new(0.0).expect("a cost"),
        tokens: UsageTokens::new(0, 0, 0, 0, None).expect("counts that fit"),
        request_count: None,
        billable_web_search_calls: 0,
        lines_added: 0,
        lines_removed: 0,
        models: Vec::new(),
        pending: Vec::new(),
        publication_backlog: Vec::new(),
        incidents: Vec::new(),
    }
}

fn owing() -> Snapshot {
    let mut snapshot = settled();
    snapshot.next_sequence = Sequence::new(2).expect("a second invocation");
    snapshot
}

fn state(updated_at_ms: i64, usage: Option<Snapshot>) -> SessionUsageState {
    SessionUsageState {
        updated_at: UnixMillis::new(updated_at_ms),
        usage,
    }
}

fn stopped_clock(now_ms: u64) -> FixedClock {
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(now_ms));
    clock
}

#[test]
fn a_checkpoint_that_owes_nothing_marks_nothing() {
    let (recovery, store) = with_recovery_dir();
    let index = index(&store);

    let checkpoint =
        block_on(index.prepare_checkpoint(&id("session-one"), &state(10, None), &settled(), &stopped_clock(100)))
            .expect("a checkpoint trogonai can prepare");

    assert!(!checkpoint.recovery_pending);
    assert!(recovery.names().is_empty());
}

#[test]
fn a_checkpoint_that_owes_something_is_marked_before_it_is_written() {
    let (_recovery, store) = with_recovery_dir();
    let index = index(&store);
    let session = id("session-one");

    let checkpoint = block_on(index.prepare_checkpoint(&session, &state(10, None), &owing(), &stopped_clock(100)))
        .expect("a checkpoint trogonai can prepare");

    assert!(checkpoint.recovery_pending);
    assert_eq!(checkpoint.timestamp, UnixMillis::new(100));
    let marker = block_on(index.marker(&session))
        .expect("a marker trogonai can read")
        .expect("a marker that is there");
    assert_eq!(marker.protected_updated_at, checkpoint.timestamp);
}

#[test]
fn a_session_that_was_already_owing_keeps_the_moment_it_has_to_replay_from() {
    let (_recovery, store) = with_recovery_dir();
    let index = index(&store);
    let session = id("session-one");

    block_on(index.prepare_checkpoint(&session, &state(10, Some(owing())), &owing(), &stopped_clock(100)))
        .expect("a checkpoint trogonai can prepare");

    let marker = block_on(index.marker(&session))
        .expect("a marker trogonai can read")
        .expect("a marker that is there");
    assert_eq!(marker.protected_updated_at, UnixMillis::new(10));
}

#[test]
fn a_checkpoint_never_names_a_moment_the_session_has_already_passed() {
    let (_recovery, store) = with_recovery_dir();
    let index = index(&store);

    let checkpoint =
        block_on(index.prepare_checkpoint(&id("session-one"), &state(500, None), &settled(), &stopped_clock(100)))
            .expect("a checkpoint trogonai can prepare");

    assert_eq!(checkpoint.timestamp, UnixMillis::new(501));
}

#[test]
fn a_checkpoint_that_settles_what_was_owed_takes_the_marker_away() {
    let (recovery, store) = with_recovery_dir();
    let index = index(&store);
    let session = id("session-one");

    let owed = block_on(index.prepare_checkpoint(&session, &state(10, None), &owing(), &stopped_clock(100)))
        .expect("a checkpoint trogonai can prepare");
    block_on(index.finish_checkpoint(&session, owed)).expect("a checkpoint trogonai can finish");
    assert_eq!(recovery.names(), ["session-one"], "what is owed stands");

    let settled_checkpoint =
        block_on(index.prepare_checkpoint(&session, &state(10, None), &settled(), &stopped_clock(200)))
            .expect("a checkpoint trogonai can prepare");
    block_on(index.finish_checkpoint(&session, settled_checkpoint)).expect("a checkpoint trogonai can finish");
    assert!(recovery.names().is_empty());
}
