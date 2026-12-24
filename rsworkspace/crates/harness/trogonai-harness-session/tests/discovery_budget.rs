//! What listing, picking and taking up the latest session cost, cold and warm.
//!
//! Each path is measured by what it reads rather than how long it takes, so the
//! budgets hold on any machine: files opened and bytes read through a counting
//! directory over an in-memory corpus. The timing run over a real disk is the
//! ignored test at the bottom, for a person to run by hand.
#![allow(clippy::expect_used)]

#[path = "support/discovery_corpus.rs"]
mod corpus;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use corpus::{
    CorpusTarget, DiskCorpus, Harness, IndexState, LongLogBytes, MemoryCorpus, PlannedSession, SessionCount,
    SessionKind,
};
use futures_executor::block_on;
use trogonai_harness_host::Environment as _;
use trogonai_harness_host::private_state::counting::{BytesRead, CountingPrivateDir, FilesOpened, ReadTally};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Mode, PrivateDirHandle};
use trogonai_harness_host_native::ProcessEnvironment;
use trogonai_harness_session::catalog_cache::CATALOG_FILE;
use trogonai_harness_session::listing::{list_page, list_resumable_page};
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::{ResumeOptions, SessionListPage, SessionListScope, SessionSummary};
use trogonai_harness_session::writable_last::writable_last_id;
use trogonai_harness_types::{Profile, SessionId};

/// How many sessions the in-memory budget corpus holds.
const BUDGET_SESSIONS: SessionCount = SessionCount(256);

/// How many of those arrive after the index was last written.
const LATE_SESSIONS: usize = 32;

/// How long the long conversation logs in a corpus are.
const LONG_LOG: LongLogBytes = LongLogBytes(256 * 1024);

/// How many sessions one listing page holds.
const PAGE: usize = 50;

/// The most a path may read: a fixed part, a part for every session it is
/// charged for, and the bytes it cannot help reading whole.
#[derive(Debug, Clone, Copy)]
struct ReadBudget {
    opened: FilesOpened,
    opened_each: FilesOpened,
    read_each: BytesRead,
}

impl ReadBudget {
    const fn new(opened: u64, opened_each: u64, read_each: u64) -> Self {
        Self {
            opened: FilesOpened(opened),
            opened_each: FilesOpened(opened_each),
            read_each: BytesRead(read_each),
        }
    }

    fn assert_admits(self, path: &str, charged: SessionCount, whole: BytesRead, tally: ReadTally) {
        let count = charged.0 as u64;
        let opened = self.opened.0 + self.opened_each.0 * count;
        let read = whole.0 + self.read_each.0 * count;
        assert!(
            tally.opened.0 <= opened && tally.read.0 <= read,
            "{path} read {tally:?}, over a budget of {opened} files and {read} bytes"
        );
    }
}

/// An index that agrees with the directory: the index and its mark, read whole,
/// and each session that will not read probed again, since none is ever in it.
/// Charged per unreadable session.
const WARM_INDEX: ReadBudget = ReadBudget::new(2, 4, 1024);

/// An index that missed sessions copied in after it: the index whole, and each
/// session it never heard of read the way a walk reads it. Charged per session
/// the index does not name, on top of the index and those sessions' own bytes.
const STALE_INDEX_LISTING: ReadBudget = ReadBudget::new(2, 6, 2 * 1024);

/// A walk with no index to go on: a handful of files per session and each one
/// read once. Charged per session, on top of the corpus read whole.
const COLD_WALK: ReadBudget = ReadBudget::new(4, 6, 1024);

/// A picker that finds the index drifted and rebuilds it: the reconcile that
/// noticed, then the walk and the stamps around it. Charged per session, on top
/// of the corpus read whole twice.
const INDEX_REBUILD: ReadBudget = ReadBudget::new(4, 8, 1024);

/// The latest writable session in this project: every candidate's head and
/// every conversation log in the project read whole. Charged per session, on
/// top of the corpus read whole.
const WRITABLE_LATEST: ReadBudget = ReadBudget::new(4, 5, 1024);

struct Memory {
    counting: Arc<CountingPrivateDir>,
    sessions: Arc<MemoryPrivateDir>,
    writable: SessionStore,
    read_only: SessionStore,
    harness: Harness,
    planned: Vec<PlannedSession>,
}

impl Memory {
    fn new(count: SessionCount) -> Self {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let sessions = home
            .put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
            .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
        let counting = CountingPrivateDir::wrap(home);
        let open = |mode| {
            corpus::store(block_on(SessionsRoot::from_home(counting.as_ref(), "/home/ada", mode)).expect("a root"))
        };
        let writable = open(OpenMode::Writable);
        let read_only = open(OpenMode::ReadOnly);
        let harness = Harness::new();
        let planned = corpus::plan(count);
        let target = MemoryCorpus(Arc::clone(&sessions));
        let (early, late) = planned.split_at(planned.len() - LATE_SESSIONS);
        corpus::materialize(&target, &writable, &harness, early, LONG_LOG);
        target.set_index(IndexState::Missing);
        picker(&writable, &harness);
        corpus::materialize(&target, &writable, &harness, late, LONG_LOG);
        Self {
            counting,
            sessions,
            writable,
            read_only,
            harness,
            planned,
        }
    }

    fn measure<T>(&self, run: impl FnOnce(&Self) -> T) -> (T, ReadTally) {
        self.counting.reset();
        let value = run(self);
        (value, self.counting.tally())
    }

    fn index_bytes(&self) -> BytesRead {
        BytesRead(
            self.sessions
                .read(trogonai_harness_session::summary_index::INDEX_FILE)
                .map_or(0, |bytes| bytes.len() as u64),
        )
    }

    fn bytes_of<'a>(&self, ids: impl IntoIterator<Item = &'a PlannedSession>) -> BytesRead {
        let mut total = 0;
        for session in ids {
            if let Some(dir) = self.sessions.dir(session.id.as_str()) {
                for name in dir.names() {
                    total += dir.read(&name).map_or(0, |bytes| bytes.len() as u64);
                }
            }
        }
        BytesRead(total)
    }

    fn late(&self) -> &[PlannedSession] {
        &self.planned[self.planned.len() - LATE_SESSIONS..]
    }

    fn unreadable(&self) -> SessionCount {
        SessionCount(
            self.planned
                .iter()
                .filter(|session| matches!(session.kind, SessionKind::Corrupt | SessionKind::NotAFile))
                .count(),
        )
    }

    fn drop_catalog(&self) {
        if self.sessions.read(CATALOG_FILE).is_some() {
            block_on(
                self.sessions
                    .remove_child(&trogonai_harness_host::LeafName::new(CATALOG_FILE).expect("a name")),
            )
            .expect("removed");
        }
    }
}

fn list(store: &SessionStore, harness: &Harness) -> SessionListPage {
    block_on(list_page(
        store,
        SessionListScope::CurrentWorkspace,
        None,
        PAGE,
        &harness.host(),
    ))
    .expect("a page")
}

fn picker(store: &SessionStore, harness: &Harness) -> Vec<SessionSummary> {
    let store = store.clone().showing(PAGE);
    block_on(list_resumable_page(
        &store,
        SessionListScope::CurrentWorkspace,
        None,
        None,
        &harness.host(),
    ))
    .expect("a page")
    .summaries
}

fn latest(store: &SessionStore, harness: &Harness) -> Option<SessionId> {
    block_on(writable_last_id(store, &ResumeOptions::default(), &harness.host())).expect("a walk")
}

fn ids(summaries: &[SessionSummary]) -> Vec<&str> {
    summaries.iter().map(|summary| summary.id.as_str()).collect()
}

fn report(path: &str, tally: ReadTally) {
    println!("{path}: files={} bytes={}", tally.opened.0, tally.read.0);
}

#[test]
fn every_discovery_path_stays_within_its_read_budget() {
    let memory = Memory::new(BUDGET_SESSIONS);
    let corpus = memory.bytes_of(&memory.planned);
    let late = memory.bytes_of(memory.late());
    let unreadable = memory.unreadable();
    let unindexed = SessionCount(LATE_SESSIONS + unreadable.0);
    let stale_index = memory.index_bytes();

    let (stale_list_page, stale_list) = memory.measure(|m| list(&m.read_only, &m.harness));
    let (stale_picker_rows, stale_picker) = memory.measure(|m| picker(&m.writable, &m.harness));

    MemoryCorpus(Arc::clone(&memory.sessions)).set_index(IndexState::Missing);
    let (cold_list_page, cold_list) = memory.measure(|m| list(&m.read_only, &m.harness));
    let (cold_picker_rows, cold_picker) = memory.measure(|m| picker(&m.writable, &m.harness));
    let index = memory.index_bytes();
    let (warm_picker_rows, warm_picker) = memory.measure(|m| picker(&m.writable, &m.harness));
    let (warm_list_page, warm_list) = memory.measure(|m| list(&m.read_only, &m.harness));

    MemoryCorpus(Arc::clone(&memory.sessions)).set_index(IndexState::Corrupt);
    let (corrupt_picker_rows, corrupt_picker) = memory.measure(|m| picker(&m.writable, &m.harness));

    memory.drop_catalog();
    let (cold_latest_id, cold_latest) = memory.measure(|m| latest(&m.writable, &m.harness));
    let (warm_latest_id, warm_latest) = memory.measure(|m| latest(&m.writable, &m.harness));

    report("list, stale index", stale_list);
    report("picker, stale index", stale_picker);
    report("list, no index", cold_list);
    report("picker, no index", cold_picker);
    report("picker, index", warm_picker);
    report("list, index", warm_list);
    report("picker, corrupt index", corrupt_picker);
    report("latest, no catalog", cold_latest);
    report("latest, catalog", warm_latest);
    println!(
        "corpus bytes={} late bytes={} index bytes={} unreadable={}",
        corpus.0, late.0, index.0, unreadable.0
    );

    let cold_rows = ids(&cold_picker_rows);
    assert!(cold_rows.contains(&memory.late()[0].id.as_str()));
    for rows in [&stale_picker_rows, &warm_picker_rows, &corrupt_picker_rows] {
        assert_eq!(ids(rows), cold_rows);
    }
    for page in [&stale_list_page, &warm_list_page] {
        assert_eq!(ids(&page.summaries), ids(&cold_list_page.summaries));
        assert_eq!(page.skipped_invalid, cold_list_page.skipped_invalid);
    }
    assert_eq!(cold_list_page.skipped_invalid, unreadable.0);
    assert_eq!(cold_latest_id, warm_latest_id);
    assert_eq!(cold_latest_id, corpus::expected_writable_latest(&memory.planned));

    WARM_INDEX.assert_admits("list, index", unreadable, index, warm_list);
    WARM_INDEX.assert_admits("picker, index", unreadable, index, warm_picker);
    STALE_INDEX_LISTING.assert_admits(
        "list, stale index",
        unindexed,
        BytesRead(stale_index.0 + late.0),
        stale_list,
    );
    INDEX_REBUILD.assert_admits(
        "picker, stale index",
        BUDGET_SESSIONS,
        BytesRead(2 * corpus.0 + stale_index.0),
        stale_picker,
    );
    for (path, tally) in [
        ("list, no index", cold_list),
        ("picker, no index", cold_picker),
        ("picker, corrupt index", corrupt_picker),
    ] {
        COLD_WALK.assert_admits(path, BUDGET_SESSIONS, corpus, tally);
    }
    for (path, tally) in [("latest, no catalog", cold_latest), ("latest, catalog", warm_latest)] {
        WRITABLE_LATEST.assert_admits(path, BUDGET_SESSIONS, corpus, tally);
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn private_dir(path: &std::path::Path) {
    fs::create_dir_all(path).expect("a directory");
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).expect("a private mode");
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

fn timed<T>(iterations: usize, mut before: impl FnMut(), mut run: impl FnMut() -> T) -> Duration {
    let samples = (0..iterations)
        .map(|_| {
            before();
            let started = Instant::now();
            std::hint::black_box(run());
            started.elapsed()
        })
        .collect();
    median(samples)
}

#[test]
#[ignore = "manual latency benchmark; run with --release --ignored --nocapture"]
fn discovery_latency_manual() {
    let counts = ProcessEnvironment
        .var("TROGONAI_AGENT_DISCOVERY_BENCH_SESSIONS")
        .unwrap_or_else(|| "1000,5000".to_owned())
        .split(',')
        .map(|value| value.parse::<usize>().expect("a session count"))
        .collect::<Vec<_>>();
    let iterations = ProcessEnvironment
        .var("TROGONAI_AGENT_DISCOVERY_BENCH_ITERATIONS")
        .map_or(5, |value| value.parse::<usize>().expect("iterations"));
    for count in counts {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).expect("time").as_nanos();
        let scratch =
            Scratch(std::env::temp_dir().join(format!("trogonai-discovery-bench-{}-{nonce}", std::process::id())));
        let sessions_path = scratch.0.join(Profile::DIR_NAME).join(Profile::SESSIONS_DIR);
        private_dir(&scratch.0);
        private_dir(&scratch.0.join(Profile::DIR_NAME));
        private_dir(&sessions_path);
        let native = trogonai_harness_host_native::open_private_dir(&scratch.0).expect("a scratch home");
        let counting = CountingPrivateDir::wrap(native);
        let open = |mode| {
            corpus::store(block_on(SessionsRoot::from_home(counting.as_ref(), &scratch.0, mode)).expect("a root"))
        };
        let writable = open(OpenMode::Writable);
        let read_only = open(OpenMode::ReadOnly);
        let harness = Harness::new();
        let planned = corpus::plan(SessionCount(count));
        let target = DiskCorpus(&sessions_path);
        let built = Instant::now();
        corpus::materialize(&target, &writable, &harness, &planned, LONG_LOG);
        let built = built.elapsed();
        let no_index = || target.set_index(IndexState::Missing);
        let no_catalog = || {
            let _ = fs::remove_file(sessions_path.join(CATALOG_FILE));
        };

        let measure = |label: &str, latency: Duration| {
            println!(
                "sessions={count} {label}: median_ms={:.3}",
                latency.as_secs_f64() * 1000.0
            );
        };
        let tally = |label: &str, run: &dyn Fn()| {
            counting.reset();
            run();
            let tally = counting.tally();
            println!(
                "sessions={count} {label}: files={} bytes={}",
                tally.opened.0, tally.read.0
            );
        };
        println!("sessions={count} corpus built in {:.1}s", built.as_secs_f64());

        measure("list cold", timed(iterations, no_index, || list(&read_only, &harness)));
        tally("list cold", &|| {
            no_index();
            list(&read_only, &harness);
        });
        measure(
            "picker cold",
            timed(iterations, no_index, || picker(&writable, &harness)),
        );
        tally("picker cold", &|| {
            no_index();
            picker(&writable, &harness);
        });
        picker(&writable, &harness);
        measure("list warm", timed(iterations, || {}, || list(&read_only, &harness)));
        tally("list warm", &|| {
            list(&read_only, &harness);
        });
        measure("picker warm", timed(iterations, || {}, || picker(&writable, &harness)));
        tally("picker warm", &|| {
            picker(&writable, &harness);
        });
        measure(
            "latest cold",
            timed(iterations, no_catalog, || latest(&writable, &harness)),
        );
        tally("latest cold", &|| {
            no_catalog();
            latest(&writable, &harness);
        });
        latest(&writable, &harness);
        measure("latest warm", timed(iterations, || {}, || latest(&writable, &harness)));
        tally("latest warm", &|| {
            latest(&writable, &harness);
        });
    }
}
