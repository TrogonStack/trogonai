use std::time::Instant;

use futures_executor::block_on;

use trogon_std::env::{ReadEnv as _, SystemEnv};

use super::*;
use futures_util::{FutureExt as _, StreamExt as _};
use std::io::Write as _;
use std::os::unix::process::CommandExt as _;
use trogonai_harness_host::ProcessIdentity;
use trogonai_harness_host::background_process::BackgroundProcesses as _;
use trogonai_harness_types::process_token::{ProcessInstanceToken, TokenMatch};

pub(super) mod cancelled_script_tests;

thread_local! {
    static SIGNAL_IDENTITY_OBSERVATION: std::cell::RefCell<Option<(ProcessId, Option<ProcessEntry>)>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn record_signal_identity_observation(table: &[ProcessEntry]) {
    SIGNAL_IDENTITY_OBSERVATION.with(|slot| {
        if let Some((pid, observed)) = slot.borrow_mut().as_mut() {
            *observed = table.iter().find(|entry| entry.pid == *pid).copied();
        }
    });
}

struct SignalIdentityObservation;

impl SignalIdentityObservation {
    fn new(pid: ProcessId) -> Self {
        SIGNAL_IDENTITY_OBSERVATION.with(|slot| {
            assert!(slot.borrow().is_none(), "one signal observation per test thread");
            *slot.borrow_mut() = Some((pid, None));
        });
        Self
    }

    fn observed(&self) -> Option<ProcessEntry> {
        SIGNAL_IDENTITY_OBSERVATION.with(|slot| slot.borrow().as_ref().unwrap().1)
    }
}

impl Drop for SignalIdentityObservation {
    fn drop(&mut self) {
        SIGNAL_IDENTITY_OBSERVATION.with(|slot| slot.borrow_mut().take());
    }
}

#[test]
fn descendant_signal_does_not_kill_a_real_unrelated_pid_with_a_stale_start_identity() {
    assert_stale_signal_safety(|descendants| descendants.signal(Signal::KILL));
}

#[test]
fn cached_observation_does_not_stamp_a_conflicting_live_process_identity() {
    assert_stale_signal_safety(|descendants| {
        let snapshot = ObservedProcesses {
            at: Instant::now(),
            table: Some(
                crate::process_lineage::NativeProcessLineage::snapshot()
                    .expect("cached observation must use a real live process table"),
            ),
        };
        descendants.apply_observation(&snapshot);
        assert_eq!(
            descendants.observed_at, None,
            "a conflicting cached identity must not stamp a successful observation"
        );
        descendants.signal(Signal::KILL);
    });
}

#[test]
fn confirmation_signal_read_adopts_a_late_real_descendant() {
    struct OwnedTree(std::process::Child);
    impl Drop for OwnedTree {
        fn drop(&mut self) {
            if let Some(group) = rustix::process::Pid::from_raw(self.0.id() as i32) {
                let _ = rustix::process::kill_process_group(group, Signal::KILL);
            }
            let _ = self.0.wait();
        }
    }

    let own_pid = ProcessId::new(i32::try_from(std::process::id()).expect("a positive pid"))
        .expect("the test process has a process id");
    let own = crate::process_lineage::NativeProcessLineage::snapshot()
        .expect("the test process is visible")
        .into_iter()
        .find(|entry| entry.pid == own_pid)
        .expect("the test process has an identity");
    let parent = OwnedTree(
        std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 30 & wait")
            .process_group(0)
            .spawn()
            .expect("a real parent fixture can start"),
    );
    let parent_pid = ProcessId::new(i32::try_from(parent.0.id()).expect("a positive pid"))
        .expect("the parent fixture has a process id");
    let deadline = Instant::now() + Duration::from_secs(2);
    let (parent_entry, child_entry) = loop {
        let table =
            crate::process_lineage::NativeProcessLineage::snapshot().expect("the real process table is readable");
        let parent_entry = table.iter().find(|entry| entry.pid == parent_pid).copied();
        let child_entry = parent_entry.and_then(|parent| {
            table
                .iter()
                .find(|entry| entry.parent == Some(parent.pid) && entry.parent_identity == Some(parent.identity))
                .copied()
        });
        if let (Some(parent_entry), Some(child_entry)) = (parent_entry, child_entry) {
            break (parent_entry, child_entry);
        }
        assert!(Instant::now() < deadline, "the real child fixture never became visible");
        thread::sleep(Duration::from_millis(5));
    };
    let mut descendants = TerminalDescendants {
        root: Some(own.pid),
        processes: vec![own, parent_entry],
        observed_at: Some(Instant::now()),
    };

    descendants.signal_known(Signal::CONT);

    assert!(
        descendants
            .processes
            .iter()
            .any(|entry| same_process(entry, &child_entry)),
        "a full confirmation read must adopt a child that became visible under a live owned ancestor"
    );

    drop(parent);
}

fn assert_stale_signal_safety(signal: impl FnOnce(&mut TerminalDescendants)) {
    struct Unrelated {
        child: std::process::Child,
        token: ProcessInstanceToken,
    }
    impl Drop for Unrelated {
        fn drop(&mut self) {
            let _ =
                crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled())
                    .signal_process(&self.child.id().to_string(), &self.token);
            let _ = self.child.wait();
        }
    }

    let scratch = crate::scratch::TempTree::new("owner-stale-identity");
    let heartbeat = scratch.path("heartbeat");
    let processes =
        crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled());
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "terminal_session::tests::detached_terminal_descendant",
            "--nocapture",
        ])
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY", scratch.path("ready"))
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT", &heartbeat)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let token = match processes.capture_token(&child.id().to_string()) {
        Ok(token) => token,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("cannot establish unrelated identity: {error}");
        }
    };
    let unrelated = Unrelated { child, token };
    wait_owner_gate(
        || scratch.path("ready").is_file() && std::fs::metadata(&heartbeat).is_ok_and(|stat| stat.len() > 0),
        "unrelated process must actually announce readiness",
    );
    let pid = ProcessId::new(i32::try_from(unrelated.child.id()).unwrap()).unwrap();
    let live = crate::process_lineage::NativeProcessLineage::snapshot()
        .unwrap()
        .into_iter()
        .find(|entry| entry.pid == pid)
        .expect("real unrelated process is visible");
    let mut stale = live;
    stale.identity = match live.identity {
        ProcessIdentity::StartedAt(value) => ProcessIdentity::StartedAt(value.wrapping_add(1)),
        ProcessIdentity::UniqueId(value) => ProcessIdentity::UniqueId(value.wrapping_add(1)),
    };
    assert_ne!(
        stale.identity, live.identity,
        "retained start identity must actually mismatch"
    );
    let root = tracked_entry(i32::MAX - 1, None, 1);
    let mut descendants = TerminalDescendants {
        root: Some(root.pid),
        processes: vec![root, stale],
        observed_at: None,
    };
    let before = std::fs::metadata(&heartbeat).unwrap().len();
    let observation = SignalIdentityObservation::new(pid);
    signal(&mut descendants);
    assert_eq!(
        descendants.processes,
        vec![root, stale],
        "a signal or unavailable first refresh must retain owner identities"
    );
    assert_eq!(
        descendants.observed_at, None,
        "unavailable refresh must not invent a successful observation timestamp"
    );
    assert_eq!(
        observation.observed(),
        Some(live),
        "the actual signal seam must read the real live identity, not pass on an unavailable snapshot"
    );
    assert_eq!(
        processes.match_token(&pid.to_string(), &unrelated.token),
        TokenMatch::Matched,
        "a stale retained start identity must never authorize KILL of the unrelated process"
    );
    wait_owner_gate(
        || std::fs::metadata(&heartbeat).is_ok_and(|stat| stat.len() > before),
        "unrelated heartbeat must actually advance after the KILL request",
    );
    println!(
        "{}",
        serde_json::json!({"scenario":"real-stale-pid-signal-safety","pid":pid.get(),
        "instance":unrelated.token.as_str(),"observed_live_identity":format!("{:?}", live.identity),
        "retained_stale_identity":format!("{:?}", stale.identity),"real_snapshot_acknowledged":true,
        "unrelated_still_matched":true,"heartbeat_advanced":true})
    );
}

#[test]
fn descendant_tracking_rejects_a_matching_parent_pid_with_a_different_parent_identity() {
    let root = tracked_entry(100, None, 1);
    let mut unrelated = tracked_entry(101, Some(100), 2);
    unrelated.parent_identity = Some(trogonai_harness_host::ProcessIdentity::UniqueId(9));
    let mut descendants = TerminalDescendants {
        root: Some(root.pid),
        processes: vec![root],
        observed_at: None,
    };
    descendants.remember(&[root, unrelated]);
    assert_eq!(
        descendants.processes,
        vec![root],
        "a parent number without its exact identity cannot confer descendant authority"
    );
}

thread_local! {
    static UNAVAILABLE_SNAPSHOT_ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn consume_unavailable_snapshot() -> bool {
    UNAVAILABLE_SNAPSHOT_ONCE.with(|armed| armed.replace(false))
}

struct OneUnavailableSnapshot;

impl OneUnavailableSnapshot {
    fn new() -> Self {
        UNAVAILABLE_SNAPSHOT_ONCE.with(|armed| assert!(!armed.replace(true)));
        Self
    }

    fn consumed(&self) -> bool {
        UNAVAILABLE_SNAPSHOT_ONCE.with(|armed| !armed.get())
    }
}

impl Drop for OneUnavailableSnapshot {
    fn drop(&mut self) {
        UNAVAILABLE_SNAPSHOT_ONCE.with(|armed| armed.set(false));
    }
}

#[test]
fn unavailable_first_refresh_retries_real_signal_observation_without_losing_owners() {
    let failure = OneUnavailableSnapshot::new();
    assert_stale_signal_safety(|descendants| descendants.signal(Signal::KILL));
    assert!(
        failure.consumed(),
        "the explicitly armed unavailable read must actually happen"
    );
}

#[test]
fn unavailable_descendant_confirmation_does_not_prove_absence_or_clear_owners() {
    let root = tracked_entry(i32::MAX - 1, None, 1);
    let child = tracked_entry(i32::MAX - 2, Some(root.pid.get()), 2);
    let mut descendants = TerminalDescendants {
        root: Some(root.pid),
        processes: vec![root, child],
        observed_at: None,
    };
    let failure = OneUnavailableSnapshot::new();
    assert!(
        descendants.any_descendant_running(),
        "unknown observation cannot prove disappearance"
    );
    assert!(
        failure.consumed(),
        "confirmation must consume the actual injected unavailable read"
    );
    assert_eq!(
        descendants.processes,
        vec![root, child],
        "unknown observation cannot erase retained owners"
    );
    assert_eq!(
        descendants.observed_at, None,
        "unknown read cannot invent successful freshness"
    );
}

thread_local! {
    static OWNER_OBSERVATION_GATE: std::cell::RefCell<Option<Arc<OwnerObservationGate>>> =
        const { std::cell::RefCell::new(None) };
}

pub(in crate::terminal_session) struct OwnerObservationGate {
    pub(in crate::terminal_session) armed: AtomicBool,
    consumed: AtomicBool,
    released: AtomicBool,
    pub(in crate::terminal_session) timed_out: AtomicBool,
    pub(in crate::terminal_session) received_release: AtomicBool,
    pub(in crate::terminal_session) entered_at: OnceLock<Instant>,
    pub(in crate::terminal_session) close_waiting_at: OnceLock<Instant>,
    released_at: OnceLock<Instant>,
    release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl OwnerObservationGate {
    pub(super) fn observe_close_lock(&self, child: &Mutex<TerminalChild>) {
        if self.armed.load(Ordering::SeqCst)
            && self.entered_at.get().is_some()
            && !self.released.load(Ordering::SeqCst)
            && matches!(child.try_lock(), Err(std::sync::TryLockError::WouldBlock))
        {
            let _ = self.close_waiting_at.set(Instant::now());
        }
    }

    pub(super) fn wait_armed(&self) {
        if !self.armed.load(Ordering::SeqCst) || self.consumed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.entered_at.set(Instant::now());
        let receiver = self.release.lock().unwrap().take().unwrap();
        match receiver.recv_timeout(Duration::from_secs(2)) {
            Ok(()) => self.received_release.store(true, Ordering::SeqCst),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => self.timed_out.store(true, Ordering::SeqCst),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => (),
        }
        let _ = self.released_at.set(Instant::now());
        self.released.store(true, Ordering::SeqCst);
    }
}

pub(super) fn take_owner_observation_gate() -> Option<Arc<OwnerObservationGate>> {
    OWNER_OBSERVATION_GATE.with(|gate| gate.borrow_mut().take())
}

pub(in crate::terminal_session) struct OwnerGateControl {
    pub(in crate::terminal_session) gate: Arc<OwnerObservationGate>,
    release: std::sync::mpsc::SyncSender<()>,
    cancel_controller: Arc<AtomicBool>,
    controller: Option<thread::JoinHandle<()>>,
}

impl OwnerGateControl {
    pub(in crate::terminal_session) fn new() -> Self {
        let (release, receiver) = std::sync::mpsc::sync_channel(1);
        let gate = Arc::new(OwnerObservationGate {
            armed: AtomicBool::new(false),
            consumed: AtomicBool::new(false),
            released: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            received_release: AtomicBool::new(false),
            entered_at: OnceLock::new(),
            close_waiting_at: OnceLock::new(),
            released_at: OnceLock::new(),
            release: Mutex::new(Some(receiver)),
        });
        OWNER_OBSERVATION_GATE.with(|slot| {
            assert!(
                slot.borrow().is_none(),
                "one specifically armed owner gate per test thread"
            );
            *slot.borrow_mut() = Some(gate.clone());
        });
        Self {
            gate,
            release,
            cancel_controller: Arc::new(AtomicBool::new(false)),
            controller: None,
        }
    }

    pub(in crate::terminal_session) fn release_guard(&self) -> OwnerGateRelease {
        OwnerGateRelease {
            release: self.release.clone(),
            cancel: self.cancel_controller.clone(),
        }
    }

    fn release_after_overlap(&mut self, hold: Duration) {
        let overlapped = *self
            .gate
            .close_waiting_at
            .get()
            .expect("a real close worker is waiting for the owner lock");
        assert!(
            !self.gate.released.load(Ordering::SeqCst),
            "owner lock must still be held at close overlap"
        );
        let release = self.release.clone();
        let cancel = self.cancel_controller.clone();
        self.controller = Some(thread::spawn(move || {
            let deadline = overlapped + hold;
            while Instant::now() < deadline && !cancel.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(10).min(deadline.saturating_duration_since(Instant::now())));
            }
            let _ = release.try_send(());
        }));
    }
}

impl Drop for OwnerGateControl {
    fn drop(&mut self) {
        self.cancel_controller.store(true, Ordering::SeqCst);
        let _ = self.release.try_send(());
        OWNER_OBSERVATION_GATE.with(|slot| {
            if slot
                .borrow()
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &self.gate))
            {
                slot.borrow_mut().take();
            }
        });
        if let Some(controller) = self.controller.take() {
            let _ = controller.join();
        }
    }
}

pub(in crate::terminal_session) struct OwnerGateRelease {
    release: std::sync::mpsc::SyncSender<()>,
    cancel: Arc<AtomicBool>,
}

impl Drop for OwnerGateRelease {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.release.try_send(());
    }
}

fn wait_owner_gate(mut ready: impl FnMut() -> bool, message: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !ready() {
        assert!(Instant::now() < deadline, "{message}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn run_owner_contention_close(hold: Option<Duration>) {
    struct Unrelated {
        child: std::process::Child,
        token: ProcessInstanceToken,
    }
    impl Drop for Unrelated {
        fn drop(&mut self) {
            let _ =
                crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled())
                    .signal_process(&self.child.id().to_string(), &self.token);
            let _ = self.child.wait();
        }
    }

    const TERMINALS: u32 = 4;
    const GRACE: Duration = Duration::from_millis(300);
    const AGGREGATE: Duration = Duration::from_millis(900);
    let mut control = OwnerGateControl::new();
    let mut handles = Vec::new();
    let mut identities = Vec::new();
    let processes =
        crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled());
    for _ in 0..TERMINALS {
        let launch = TerminalLaunch::bare(
            trogonai_harness_host::Command::new("sh")
                .arg("-c")
                .arg(r#"trap '' TERM; sh -c 'trap "" TERM; printf "OWNER_DESCENDANT_READY %s\n" "$$"; exec sleep 60' & printf 'OWNER_READY\n'; wait"#),
            TerminalSize::new(24, 80),
        );
        let mut handle = ClosingTerminal(block_on(NativeTerminalSessions::new().open(launch)).unwrap());
        let mut events = handle.0.events().unwrap();
        let mut bytes = Vec::new();
        let mut pid = None;
        let mut descendant = None;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match events.next().now_or_never() {
                Some(Some(Ok(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(found))))) => pid = Some(found),
                Some(Some(Ok(TerminalEvent::Output(output)))) => bytes.extend(output),
                Some(Some(Ok(TerminalEvent::Ended(_)))) | Some(None) => {
                    panic!("owned terminal ended before actual readiness")
                }
                Some(Some(Err(error))) => panic!("owned readiness failed: {error}"),
                _ => (),
            }
            if let Some(found) = String::from_utf8_lossy(&bytes)
                .lines()
                .find_map(|line| line.trim().strip_prefix("OWNER_DESCENDANT_READY ")?.parse::<i32>().ok())
            {
                descendant = Some(ProcessId::new(found).expect("public descendant PID must be valid"));
            }
            if pid.is_some()
                && descendant.is_some()
                && bytes.windows(b"OWNER_READY".len()).any(|part| part == b"OWNER_READY")
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "TERM handler and public output must actually be ready"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let root = pid.unwrap();
        let descendant = descendant.unwrap();
        assert_ne!(root, descendant, "stable descendant must be a distinct process");
        for (role, pid) in [("root", root), ("descendant", descendant)] {
            let token = processes.capture_token(&pid.to_string()).unwrap();
            assert_eq!(
                processes.match_token(&pid.to_string(), &token),
                TokenMatch::Matched,
                "readiness must establish each live owned process identity"
            );
            identities.push((role, pid, token));
        }
        drop(events);
        handles.push(handle);
    }

    let scratch = crate::scratch::TempTree::new("owner-contention-unrelated");
    let heartbeat = scratch.path("heartbeat");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "terminal_session::tests::detached_terminal_descendant",
            "--nocapture",
        ])
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY", scratch.path("ready"))
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT", &heartbeat)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let token = match processes.capture_token(&child.id().to_string()) {
        Ok(token) => token,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("cannot establish the owned unrelated fixture identity: {error}");
        }
    };
    let unrelated = Unrelated { child, token };
    wait_owner_gate(
        || scratch.path("ready").is_file() && std::fs::metadata(&heartbeat).is_ok_and(|stat| stat.len() > 0),
        "unrelated fixture must actually be ready",
    );
    let before = std::fs::metadata(&heartbeat).unwrap().len();
    let _release_on_failure = control.release_guard();
    if hold.is_some() {
        control.gate.armed.store(true, Ordering::SeqCst);
        wait_owner_gate(
            || control.gate.entered_at.get().is_some(),
            "supervisor must acknowledge holding its actual child lock",
        );
    }
    let started = Instant::now();
    let mut closing = Box::pin(futures_util::future::join_all(
        handles.iter().map(|handle| handle.0.close(GRACE)),
    ));
    assert!(
        closing
            .as_mut()
            .poll(&mut std::task::Context::from_waker(futures_util::task::noop_waker_ref()))
            .is_pending()
    );
    if let Some(hold) = hold {
        wait_owner_gate(
            || control.gate.close_waiting_at.get().is_some(),
            "close worker must overlap the acknowledged owner lock",
        );
        control.release_after_overlap(hold);
    }
    block_on(closing);
    let elapsed = started.elapsed();
    if let Some(hold) = hold {
        assert!(
            !control.gate.timed_out.load(Ordering::SeqCst),
            "finite gate fallback cannot count as intended RED"
        );
        assert!(
            control.gate.received_release.load(Ordering::SeqCst),
            "controller must actually release the gate"
        );
        let overlap = *control.gate.close_waiting_at.get().unwrap();
        let entered = *control.gate.entered_at.get().unwrap();
        let released = *control.gate.released_at.get().unwrap();
        assert!(
            entered <= overlap && released.duration_since(overlap) >= hold,
            "acknowledged close overlap must span its intended bounded hold"
        );
    }
    let mut cleanup = Vec::new();
    for (role, pid, token) in identities {
        let state = processes.match_token(&pid.to_string(), &token);
        // A token still matches a zombie, so a killed orphan that its
        // reaper has not yet collected reads as `Matched`; it has ended
        // all the same.
        let ended =
            matches!(state, TokenMatch::Missing | TokenMatch::Mismatched) || ended_or_awaiting_another_reaper(pid);
        cleanup.push(serde_json::json!({"role":role,"pid":pid.get(),"instance":token.as_str(),"after_close":format!("{state:?}"),"ended":ended}));
        assert!(
            ended,
            "owned {role} process instance must be gone before public close returns"
        );
    }
    assert_eq!(
        processes.match_token(&unrelated.child.id().to_string(), &unrelated.token),
        TokenMatch::Matched,
        "cleanup must retain unrelated process identity"
    );
    assert!(
        std::fs::metadata(&heartbeat).unwrap().len() > before,
        "unrelated process must continue its actual heartbeat"
    );
    println!(
        "{}",
        serde_json::json!({"scenario":"public-owner-lock-contention","contended":hold.is_some(),"terminals":TERMINALS,"grace_ms":GRACE.as_millis(),"aggregate_limit_ms":AGGREGATE.as_millis(),"elapsed_ns":elapsed.as_nanos(),"cleanup":cleanup,"unrelated_pid":unrelated.child.id(),"unrelated_instance":unrelated.token.as_str(),"actual_close_overlap_ms":hold.map(|_|control.gate.released_at.get().unwrap().duration_since(*control.gate.close_waiting_at.get().unwrap()).as_millis()),"gate_timed_out":control.gate.timed_out.load(Ordering::SeqCst)})
    );
    assert!(
        elapsed < AGGREGATE,
        "public close must include acknowledged owner-lock contention in the existing 900ms aggregate; observed {elapsed:?}"
    );
}

#[test]
fn owner_contention_public_close_without_a_hold_preserves_cleanup_and_the_existing_bound() {
    run_owner_contention_close(None);
}

#[test]
fn owner_contention_public_close_does_not_restart_grace_after_acknowledged_lock_wait() {
    run_owner_contention_close(Some(Duration::from_millis(700)));
}

thread_local! {
    static READ_START_GATE: std::cell::RefCell<Option<std::sync::mpsc::Receiver<()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn take_read_start_gate() -> Option<std::sync::mpsc::Receiver<()>> {
    READ_START_GATE.with(|gate| gate.borrow_mut().take())
}

pub(super) fn wait_read_start_gate(gate: Option<std::sync::mpsc::Receiver<()>>) {
    if let Some(gate) = gate {
        let _ = gate.recv();
    }
}

struct PausedReaderStart {
    release: Option<std::sync::mpsc::Sender<()>>,
}

impl PausedReaderStart {
    fn new() -> Self {
        let (release, reader) = std::sync::mpsc::channel();
        READ_START_GATE.with(|gate| {
            assert!(gate.borrow().is_none(), "this test has no other paused reader");
            *gate.borrow_mut() = Some(reader);
        });
        Self { release: Some(release) }
    }

    fn release(mut self) {
        drop(self.release.take());
    }
}

impl Drop for PausedReaderStart {
    fn drop(&mut self) {
        READ_START_GATE.with(|gate| {
            gate.borrow_mut().take();
        });
        drop(self.release.take());
    }
}

struct ClosingTerminal(Box<dyn TerminalHandle>);

impl Drop for ClosingTerminal {
    fn drop(&mut self) {
        block_on(self.0.close(Duration::from_millis(100)));
    }
}

fn output_launch(scratch: &crate::scratch::TempTree, script: &str) -> TerminalLaunch {
    let mut command = trogonai_harness_host::Command::new("/bin/sh").arg("-c");
    if cfg!(target_os = "macos") {
        // Darwin's session leader waits for queued output to drain and then revokes the tty
        // on exit (see launcher_tail/tests.rs). Keep it alive while the command exits.
        command = command
            .arg(
                r#"/bin/sh -c "$1" && : > command-exited || exit 73
                   attempts=0
                   while [ ! -f output-written ]; do
                       attempts=$((attempts + 1))
                       [ "$attempts" -lt 500 ] || exit 74
                       /bin/sleep 0.01
                   done"#,
            )
            .arg("terminal-output-fixture");
    }
    TerminalLaunch::bare(
        command
            .arg(script)
            .current_dir(scratch.root())
            .with_only(std::collections::BTreeMap::new()),
        TerminalSize::new(24, 80),
    )
}

fn wait_for_output_command_exit(
    scratch: &crate::scratch::TempTree,
    leader: ProcessId,
    deadline: Instant,
    may_be_reaped: bool,
) {
    let marker = scratch.path("command-exited");
    let pid = rustix::process::Pid::from_raw(leader.get()).expect("a positive command PID");
    loop {
        if cfg!(target_os = "macos") {
            if marker.exists() {
                return;
            }
        } else {
            match rustix::process::waitid(
                rustix::process::WaitId::Pid(pid),
                rustix::process::WaitIdOptions::EXITED
                    | rustix::process::WaitIdOptions::NOHANG
                    | rustix::process::WaitIdOptions::NOWAIT,
            ) {
                Ok(Some(status)) if status.exited() || status.killed() || status.dumped() => {
                    assert_eq!(status.exit_status(), Some(0), "the command exits successfully");
                    return;
                }
                Err(Errno::CHILD) if may_be_reaped => return,
                Ok(_) | Err(Errno::INTR) => {}
                Err(error) => panic!("the owned command's exit cannot be observed: {error}"),
            }
        }
        assert!(Instant::now() < deadline, "command exit timed out");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn command_exit_before_reader_start_keeps_final_output() {
    let scratch = crate::scratch::TempTree::new("final-output-before-reader");
    let launch = output_launch(&scratch, "printf FINAL_OUTPUT_SENTINEL && : > output-written");
    let reader_gate = PausedReaderStart::new();
    let mut handle =
        ClosingTerminal(block_on(NativeTerminalSessions::new().open(launch)).expect("the terminal command starts"));
    // Unwinding must release the reader before ClosingTerminal waits for the child.
    let pause = reader_gate;
    let mut events = handle.0.events().expect("the terminal has one event stream");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut observed = Vec::new();
    let pid = loop {
        match events.next().now_or_never() {
            Some(Some(Ok(event))) => {
                let pid = match &event {
                    TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(pid)) => Some(*pid),
                    _ => None,
                };
                observed.push(event);
                if let Some(pid) = pid {
                    break pid;
                }
            }
            Some(other) => panic!("the command did not start: {other:?}; {observed:?}"),
            None => {
                assert!(Instant::now() < deadline, "command startup timed out");
                thread::yield_now();
            }
        }
    };
    wait_for_output_command_exit(&scratch, pid, deadline, false);
    pause.release();
    loop {
        match events.next().now_or_never() {
            Some(Some(Ok(event))) => observed.push(event),
            Some(Some(Err(error))) => panic!("terminal event failed: {error}; {observed:?}"),
            Some(None) => break,
            None => {
                assert!(Instant::now() < deadline, "the terminal did not finish: {observed:?}");
                thread::yield_now();
            }
        }
    }
    let output: Vec<_> = observed
        .iter()
        .filter_map(|event| match event {
            TerminalEvent::Output(bytes) => Some(bytes.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    assert_eq!(output, b"FINAL_OUTPUT_SENTINEL", "events: {observed:?}");
    assert!(
        matches!(observed.last(), Some(TerminalEvent::Ended(ExitStatus::Code(0)))),
        "completion must follow the final bytes: {observed:?}"
    );
}

#[test]
fn descendant_output_after_root_exit_reaches_the_session() {
    const SENTINEL: &[u8] = b"DESCENDANT_AFTER_ROOT_SENTINEL";
    const EXPIRED: &[u8] = b"DESCENDANT_RELEASE_EXPIRED";
    let scratch = crate::scratch::TempTree::new("descendant-output-after-root");
    let release = scratch.path("release-descendant");
    let launch = output_launch(
        &scratch,
        // Linux hangs up the foreground group on leader exit. The descendant must inherit
        // the ignored hangup so its post-exit write can exercise the reader.
        "trap '' HUP; ( attempts=0; while [ ! -f release-descendant ]; do \
         attempts=$((attempts + 1)); \
         if [ \"$attempts\" -ge 500 ]; then \
         printf DESCENDANT_RELEASE_EXPIRED; exit 72; fi; \
         /bin/sleep 0.01; done; \
         printf DESCENDANT_AFTER_ROOT_SENTINEL && : > output-written ) & exit 0",
    );
    let opened = block_on(NativeTerminalSessions::new().open(launch));
    let mut handle = match opened {
        Ok(handle) => ClosingTerminal(handle),
        Err(TerminalSessionError::Unsupported | TerminalSessionError::Refused(_)) => {
            panic!("PTY_ADMISSION_SETUP_REFUSAL")
        }
        Err(error) => panic!("the terminal command did not start: {error}"),
    };
    let mut events = handle.0.events().expect("the terminal has one event stream");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut observed = Vec::new();
    let root = loop {
        match events.next().now_or_never() {
            Some(Some(Ok(event))) => {
                let pid = match &event {
                    TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(pid)) => Some(*pid),
                    _ => None,
                };
                observed.push(event);
                if let Some(pid) = pid {
                    break pid;
                }
            }
            Some(other) => panic!("the command did not start: {other:?}; {observed:?}"),
            None => {
                assert!(Instant::now() < deadline, "command startup timed out");
                thread::yield_now();
            }
        }
    };
    wait_for_output_command_exit(&scratch, root, deadline, true);
    assert!(
        !observed.iter().any(|event| matches!(
            event,
            TerminalEvent::Output(bytes) if bytes.windows(SENTINEL.len()).any(|window| window == SENTINEL)
        )),
        "descendant output arrived before the root exit observation: {observed:?}"
    );
    std::fs::write(&release, b"root exit observed").expect("release descendant output");
    loop {
        match events.next().now_or_never() {
            Some(Some(Ok(event))) => {
                let ended = matches!(event, TerminalEvent::Ended(_));
                observed.push(event);
                if ended {
                    break;
                }
            }
            Some(Some(Err(error))) => panic!("terminal event failed: {error}; {observed:?}"),
            Some(None) => break,
            None => {
                assert!(Instant::now() < deadline, "the terminal did not finish: {observed:?}");
                thread::yield_now();
            }
        }
    }
    let output: Vec<u8> = observed
        .iter()
        .filter_map(|event| match event {
            TerminalEvent::Output(bytes) => Some(bytes.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    assert!(
        !output.windows(EXPIRED.len()).any(|window| window == EXPIRED),
        "DESCENDANT_RELEASE_SETUP_TIMEOUT: {observed:?}"
    );
    assert!(
        output.windows(SENTINEL.len()).any(|window| window == SENTINEL),
        "descendant output after root exit must reach the session: {observed:?}"
    );
    assert!(
        matches!(observed.last(), Some(TerminalEvent::Ended(ExitStatus::Code(0)))),
        "Ended must follow the descendant sentinel: {observed:?}"
    );
}

#[test]
fn root_exit_hangs_up_an_untrapped_background_descendant() {
    const SURVIVED: &[u8] = b"DESCENDANT_SURVIVED_HANGUP";
    let launch = TerminalLaunch::bare(
        trogonai_harness_host::Command::new("/bin/sh")
            .arg("-c")
            // The descendant waits for a line from the terminal. The root
            // leads the session, so the kernel hangs the descendant up before
            // the root's exit can be waited for. The line sent after that
            // wait can only be answered by a descendant that survived.
            .arg("exec 3<&0; ( read -r _ <&3; printf DESCENDANT_SURVIVED_HANGUP ) & echo started")
            .with_only(std::collections::BTreeMap::new()),
        TerminalSize::new(24, 80),
    );
    let mut handle =
        ClosingTerminal(block_on(NativeTerminalSessions::new().open(launch)).expect("the terminal command starts"));
    let mut events = handle.0.events().expect("the terminal has one event stream");
    let root = block_on(async {
        loop {
            match events.next().await {
                Some(Ok(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(pid)))) => break pid,
                Some(Ok(_)) => {}
                other => panic!("the command did not start: {other:?}"),
            }
        }
    });
    let root = rustix::process::Pid::from_raw(root.get()).expect("a positive command PID");
    loop {
        match rustix::process::waitid(
            rustix::process::WaitId::Pid(root),
            rustix::process::WaitIdOptions::EXITED | rustix::process::WaitIdOptions::NOWAIT,
        ) {
            // The supervisor already reaped it, so it has exited too.
            Ok(_) | Err(Errno::CHILD) => break,
            Err(Errno::INTR) => {}
            Err(error) => panic!("the owned command's exit cannot be observed: {error}"),
        }
    }
    // A session whose descendant was hung up may have ended and refuse this.
    let _ = block_on(handle.0.write(b"\n"));
    // Ends only once nothing holds the terminal, so the descendant is gone.
    let observed = drain(events);
    let output: Vec<u8> = observed
        .iter()
        .filter_map(|event| match event {
            Ok(TerminalEvent::Output(bytes)) => Some(bytes.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    let printed = |needle: &[u8]| output.windows(needle.len()).any(|window| window == needle);
    assert!(printed(b"started"), "the root forked the descendant: {observed:?}");
    assert!(!printed(SURVIVED), "the descendant outlived the root: {observed:?}");
    assert!(
        matches!(observed.last(), Some(Ok(TerminalEvent::Ended(ExitStatus::Code(0))))),
        "the root exits successfully: {observed:?}"
    );
}

fn tracked_entry(pid: i32, parent: Option<i32>, identity: u64) -> ProcessEntry {
    ProcessEntry {
        pid: ProcessId::new(pid).expect("a positive fixture process id"),
        parent: parent.and_then(ProcessId::new),
        identity: trogonai_harness_host::ProcessIdentity::UniqueId(identity),
        parent_identity: parent.map(|_| trogonai_harness_host::ProcessIdentity::UniqueId(1)),
    }
}

#[test]
fn descendant_tracking_retries_an_initially_unavailable_root_snapshot() {
    let root = tracked_entry(i32::MAX - 1, None, 1);
    let child = tracked_entry(i32::MAX - 2, Some(root.pid.get()), 2);
    let mut descendants = TerminalDescendants::new(Some(root.pid));
    assert!(descendants.processes.is_empty());
    descendants.remember(&[root, child]);
    assert_eq!(descendants.processes, vec![root, child]);
}

#[test]
fn descendant_tracking_does_not_accumulate_exited_processes() {
    let root = tracked_entry(100, None, 1);
    let child = tracked_entry(101, Some(100), 2);
    let mut descendants = TerminalDescendants {
        root: Some(root.pid),
        processes: vec![root, child],
        observed_at: None,
    };
    descendants.remember(&[root]);
    assert_eq!(descendants.processes, vec![root]);
}

fn drain(mut events: TerminalEvents) -> Vec<Result<TerminalEvent, TerminalSessionError>> {
    block_on(async {
        let mut collected = Vec::new();
        while let Some(item) = std::future::poll_fn(|cx| events.as_mut().poll_next(cx)).await {
            collected.push(item);
        }
        collected
    })
}

#[test]
fn a_direct_spawn_reports_prepared_then_its_output_then_how_it_ended() {
    let sessions = NativeTerminalSessions::new();
    let launch = TerminalLaunch::bare(
        trogonai_harness_host::Command::new("sh").arg("-c").arg("printf hi"),
        TerminalSize::new(24, 80),
    );
    let mut handle = block_on(sessions.open(launch)).expect("sh is available on this host");
    let events = handle.events().expect("nothing has read the events yet");
    let events = drain(events);

    assert_eq!(
        events.first(),
        Some(&Ok(TerminalEvent::Lifecycle(TerminalLifecycle::Prepared))),
        "the session reports itself prepared before anything else"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            Ok(TerminalEvent::Output(bytes)) if bytes.windows(2).any(|w| w == b"hi")
        )),
        "the command's own output reaches the events stream: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Ok(TerminalEvent::Lifecycle(TerminalLifecycle::ShellReady(_))))),
        "a successfully spawned shell is reported ready: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            Ok(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(_)))
        )),
        "a successfully spawned command is reported started: {events:?}"
    );
    assert!(
        matches!(events.last(), Some(Ok(TerminalEvent::Ended(ExitStatus::Code(0))))),
        "the run's outcome is the last thing reported: {events:?}"
    );
}

#[test]
fn a_second_call_to_events_finds_nothing_left_for_it() {
    let sessions = NativeTerminalSessions::new();
    let launch = TerminalLaunch::bare(trogonai_harness_host::Command::new("true"), TerminalSize::new(24, 80));
    let mut handle = block_on(sessions.open(launch)).expect("true is available on this host");
    assert!(handle.events().is_some());
    assert!(
        handle.events().is_none(),
        "a second reader would only see what the first one left"
    );
}

#[test]
fn writing_after_close_is_refused_once_the_session_has_ended() {
    let sessions = NativeTerminalSessions::new();
    let launch = TerminalLaunch::bare(trogonai_harness_host::Command::new("true"), TerminalSize::new(24, 80));
    let mut handle = block_on(sessions.open(launch)).expect("true is available on this host");
    let events = handle.events().expect("nothing has read the events yet");
    drain(events);
    block_on(handle.close(Duration::from_millis(50)));
    assert_eq!(block_on(handle.write(b"more")), Err(TerminalSessionError::Ended));
    assert_eq!(
        block_on(handle.signal(TerminalSignal::Kill)),
        Err(TerminalSessionError::Ended)
    );
}

#[test]
fn a_command_that_never_started_is_refused_rather_than_reported_as_open() {
    let sessions = NativeTerminalSessions::new();
    let launch = TerminalLaunch::bare(
        trogonai_harness_host::Command::new("trogonai-terminal-session-test-command-that-does-not-exist"),
        TerminalSize::new(24, 80),
    );
    assert!(block_on(sessions.open(launch)).is_err());
}

#[test]
fn close_does_not_return_until_the_child_has_been_reaped() {
    let sessions = NativeTerminalSessions::new();
    let launch = TerminalLaunch::bare(
        trogonai_harness_host::Command::new("sh").arg("-c").arg("sleep 30"),
        TerminalSize::new(24, 80),
    );
    let mut handle = block_on(sessions.open(launch)).expect("sh is available on this host");
    let events = handle.events().expect("nothing has read the events yet");

    block_on(handle.close(Duration::from_millis(10)));

    assert_eq!(block_on(handle.write(b"more")), Err(TerminalSessionError::Ended));
    assert!(
        drain(events)
            .iter()
            .any(|event| matches!(event, Ok(TerminalEvent::Ended(_)))),
        "close returns only after the supervisor reports the reaped child"
    );
}

#[test]
fn closes_awaited_together_share_one_grace_period() {
    const TERMINALS: u32 = 4;
    const GRACE: Duration = Duration::from_millis(300);
    let sessions = NativeTerminalSessions::new();
    let mut handles = Vec::new();
    for _ in 0..TERMINALS {
        let launch = TerminalLaunch::bare(
            trogonai_harness_host::Command::new("sh")
                .arg("-c")
                .arg("trap '' TERM; while :; do sleep 0.02; done"),
            TerminalSize::new(24, 80),
        );
        let mut handle = block_on(sessions.open(launch)).expect("sh is available on this host");
        drop(handle.events());
        handles.push(handle);
    }
    thread::sleep(Duration::from_millis(100));

    let started = Instant::now();
    block_on(futures_util::future::join_all(
        handles.iter().map(|handle| handle.close(GRACE)),
    ));
    let elapsed = started.elapsed();

    assert!(
        elapsed < GRACE * (TERMINALS - 1),
        "closing {TERMINALS} TERM-ignoring terminals together took {elapsed:?}, as if each \
         waited out its own {GRACE:?} grace one after another"
    );
}

#[test]
fn close_kills_a_term_ignoring_descendant_after_its_leader_exits() {
    run_descendant_close_scenario(LeaderExit::OnTermination);
}

#[test]
fn descendant_readiness_includes_heartbeat_before_close() {
    run_descendant_close_scenario(LeaderExit::PausedAfterReadiness);
}

#[test]
fn close_kills_a_term_ignoring_descendant_after_a_natural_leader_exit() {
    run_descendant_close_scenario(LeaderExit::Naturally);
}

#[test]
fn close_kills_natural_exit_descendants_without_an_output_subscriber() {
    run_descendant_close_scenario(LeaderExit::NaturallyWithoutSubscriber);
}

#[test]
fn close_kills_a_detached_descendant_after_its_leader_exits() {
    run_descendant_close_scenario(LeaderExit::DetachedOnTermination);
}

#[test]
fn close_kills_a_detached_descendant_after_a_natural_leader_exit() {
    run_descendant_close_scenario(LeaderExit::DetachedNaturally);
}

#[test]
fn detached_descendants_share_the_terminal_close_grace_period() {
    run_descendant_close_scenario(LeaderExit::DetachedMany);
}

#[test]
fn close_kills_a_detached_descendant_forked_by_a_nonleader_thread() {
    run_descendant_close_scenario(LeaderExit::DetachedNonleaderThread);
}

/// Whether `pid` is a zombie right now, read independently of
/// [`crate::process_lineage::NativeProcessLineage`] so this check is not
/// the same code path the test below is trying to prove.
fn fixture_is_zombie(pid: ProcessId) -> bool {
    crate::test_liveness::is_zombie(pid.get())
}

/// See [`crate::test_liveness::ended_or_awaiting_another_reaper`].
pub(super) fn ended_or_awaiting_another_reaper(pid: ProcessId) -> bool {
    crate::test_liveness::ended_or_awaiting_another_reaper(pid.get())
}

#[test]
fn close_does_not_wait_out_the_grace_period_for_an_already_exited_zombie_descendant() {
    let mut zombie = std::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 0.3")
        .spawn()
        .expect("sh is available on this host");
    let pid = ProcessId::new(i32::try_from(zombie.id()).expect("a positive pid"))
        .expect("a spawned child has a positive pid");

    // Captured while still alive: a zombie no longer appears in a
    // snapshot, so its entry could not be read back out afterward.
    let capture_deadline = Instant::now() + Duration::from_secs(5);
    let entry = loop {
        if let Ok(table) = crate::process_lineage::NativeProcessLineage::snapshot()
            && let Some(entry) = table.iter().find(|entry| entry.pid == pid)
        {
            break *entry;
        }
        assert!(
            Instant::now() < capture_deadline,
            "never observed the fixture child alive in a snapshot"
        );
        thread::sleep(Duration::from_millis(5));
    };

    let zombie_deadline = Instant::now() + Duration::from_secs(5);
    while !fixture_is_zombie(pid) {
        assert!(
            Instant::now() < zombie_deadline,
            "the fixture child never became a zombie"
        );
        thread::sleep(Duration::from_millis(5));
    }

    let mut leader = std::process::Command::new("sh")
        .arg("-c")
        .arg("true")
        .spawn()
        .expect("sh is available on this host");
    leader.wait().expect("the dummy leader exits immediately");

    let mut child = TerminalChild {
        child: leader,
        status: Some(ExitStatus::Code(0)),
        descendants: TerminalDescendants {
            root: Some(entry.pid),
            processes: vec![entry],
            observed_at: None,
        },
    };

    let started = Instant::now();
    child.wait_for_descendants_killed(DESCENDANT_EXIT_GRACE);
    assert!(
        started.elapsed() < DESCENDANT_EXIT_GRACE / 4,
        "a zombie descendant must not hold close to the full grace period: {:?}",
        started.elapsed()
    );

    let _ = zombie.wait();
}

#[test]
fn nonleader_terminal_parent() {
    if SystemEnv
        .var_os("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY")
        .is_none()
    {
        return;
    }
    let mut child = thread::spawn(|| {
        #[cfg(target_os = "linux")]
        {
            let stat = std::fs::read_to_string("/proc/thread-self/stat")
                .expect("the forking thread has its own process entry");
            let tid = stat.split_whitespace().next().expect("the thread ID");
            assert_ne!(
                tid,
                std::process::id().to_string(),
                "the fork must come from a nonleader thread"
            );
        }
        std::process::Command::new(std::env::current_exe().expect("the test executable"))
            .args([
                "--exact",
                "terminal_session::tests::detached_terminal_descendant",
                "--nocapture",
            ])
            .spawn()
            .expect("the nonleader thread forks its detached descendant")
    })
    .join()
    .expect("the forking thread completes");
    child.wait().expect("the fixture descendant remains waitable");
}

#[test]
fn natural_completion_kills_a_detached_descendant_that_closed_its_terminal() {
    run_descendant_close_scenario(LeaderExit::DetachedWithoutTerminal);
}

#[test]
fn detached_terminal_descendant() {
    let Some(ready) = SystemEnv.var_os("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY") else {
        return;
    };
    let heartbeat = SystemEnv
        .var_os("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT")
        .expect("the descendant has a private heartbeat path");
    rustix::process::setsid().expect("the descendant can leave its leader's process group");
    let _ignored = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::new(AtomicBool::new(false)))
        .expect("the descendant can ignore termination");
    let _hangup = signal_hook::flag::register(signal_hook::consts::SIGHUP, Arc::new(AtomicBool::new(false)))
        .expect("the descendant can ignore hangup");
    std::fs::write(&heartbeat, b"x").expect("the descendant writes before announcing itself");
    std::fs::write(ready, std::process::id().to_string()).expect("the descendant announces itself");
    for _ in 0..500 {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&heartbeat)
            .expect("the heartbeat can be opened")
            .write_all(b"x")
            .expect("the descendant remains observable");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn confirmation_signal_snapshot_omission_does_not_forget_a_live_detached_descendant() {
    run_descendant_close_scenario(LeaderExit::ConfirmationSnapshotOmission);
}

#[test]
fn confirmation_decision_snapshot_omission_does_not_forget_a_live_detached_descendant() {
    run_descendant_close_scenario_with_omission(
        LeaderExit::ConfirmationSnapshotOmission,
        confirmation_snapshot_test::Omission::Decision,
    );
}

#[test]
fn natural_cleanup_detached_descendant() {
    let Some(expired) = SystemEnv.var_os("TROGONAI_AGENT_TEST_NATURAL_CLEANUP_EXPIRED") else {
        return;
    };
    detached_terminal_descendant();
    std::fs::write(expired, b"expired").expect("natural self-expiry must remain distinguishable from cleanup");
}

#[test]
fn natural_completion_retries_validation_after_one_cleanup_snapshot_failure() {
    struct CheckedChild {
        pid: rustix::process::Pid,
        token: trogonai_harness_types::process_token::ProcessInstanceToken,
        child: Option<std::process::Child>,
    }

    impl Drop for CheckedChild {
        fn drop(&mut self) {
            let _ =
                crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled())
                    .signal_process(&self.pid.as_raw_nonzero().get().to_string(), &self.token);
            if let Some(child) = &mut self.child {
                let _ = child.wait();
            }
        }
    }

    let scratch = crate::scratch::TempTree::new("terminal-natural-cleanup-read-error");
    let ready = scratch.path("descendant.pid");
    let heartbeat = scratch.path("heartbeat");
    let expired = scratch.path("expired");
    let release = scratch.path("root-release");
    let unrelated_ready = scratch.path("unrelated.pid");
    let unrelated_heartbeat = scratch.path("unrelated-heartbeat");
    let unrelated_expired = scratch.path("unrelated-expired");
    let executable = std::env::current_exe().expect("the fixture re-executes itself");
    let background =
        crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled());
    let unrelated_child = std::process::Command::new(&executable)
        .args([
            "--exact",
            "terminal_session::tests::natural_cleanup_detached_descendant",
            "--nocapture",
        ])
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY", &unrelated_ready)
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT", &unrelated_heartbeat)
        .env("TROGONAI_AGENT_TEST_NATURAL_CLEANUP_EXPIRED", &unrelated_expired)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("an unrelated real process starts");
    let unrelated_pid =
        rustix::process::Pid::from_raw(i32::try_from(unrelated_child.id()).expect("the real unrelated PID"))
            .expect("the unrelated PID is positive");
    let unrelated = CheckedChild {
        pid: unrelated_pid,
        token: background
            .capture_token(&unrelated_child.id().to_string())
            .expect("the real unrelated birth token"),
        child: Some(unrelated_child),
    };

    let probe = natural_cleanup_test::arm();
    let mut command = trogonai_harness_host::Command::new("/bin/sh")
        .arg("-c")
        .arg(r#""$3" --exact terminal_session::tests::natural_cleanup_detached_descendant --nocapture </dev/null >/dev/null 2>&1 & n=0; while [ ! -s "$4" ]; do n=$((n+1)); [ "$n" -lt 500 ] || exit 23; sleep 0.01; done; exit 0"#)
        .arg("leader").arg(ready.to_string_lossy()).arg(heartbeat.to_string_lossy())
        .arg(executable.to_string_lossy()).arg(release.to_string_lossy());
    command.env.insert(
        "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY".to_owned(),
        ready.to_string_lossy().into_owned(),
    );
    command.env.insert(
        "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT".to_owned(),
        heartbeat.to_string_lossy().into_owned(),
    );
    command.env.insert(
        "TROGONAI_AGENT_TEST_NATURAL_CLEANUP_EXPIRED".to_owned(),
        expired.to_string_lossy().into_owned(),
    );
    let mut handle = ClosingTerminal(
        block_on(NativeTerminalSessions::new().open(TerminalLaunch::bare(command, TerminalSize::new(24, 80))))
            .expect("public open starts the real owned root"),
    );
    let mut events = handle.0.events().expect("the actual terminal events");
    let started_deadline = Instant::now() + Duration::from_secs(5);
    let root = loop {
        match events.next().now_or_never() {
            Some(Some(Ok(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(pid))))) => break pid,
            Some(Some(Err(error))) => panic!("start failed: {error}"),
            Some(None) => panic!("events ended before CommandStarted"),
            _ => {}
        }
        assert!(Instant::now() < started_deadline, "CommandStarted was not published");
        thread::sleep(CLOSE_POLL_INTERVAL);
    };
    let ready_deadline = Instant::now() + Duration::from_secs(2);
    let target_pid = loop {
        if let Ok(pid) = std::fs::read_to_string(&ready)
            && let Ok(pid) = pid.parse()
            && let Some(pid) = rustix::process::Pid::from_raw(pid)
            && std::fs::metadata(&heartbeat).is_ok_and(|file| file.len() > 0)
            && std::fs::metadata(&unrelated_ready).is_ok_and(|file| file.len() > 0)
            && std::fs::metadata(&unrelated_heartbeat).is_ok_and(|file| file.len() > 0)
        {
            break pid;
        }
        assert!(
            Instant::now() < ready_deadline,
            "both real descendants must announce heartbeats"
        );
        thread::sleep(CLOSE_POLL_INTERVAL);
    };
    let target = CheckedChild {
        pid: target_pid,
        token: background
            .capture_token(&target_pid.as_raw_nonzero().get().to_string())
            .expect("the real target birth token"),
        child: None,
    };
    let unrelated_entry = crate::process_lineage::NativeProcessLineage::snapshot()
        .expect("the unrelated identity is readable")
        .into_iter()
        .find(|entry| entry.pid.get() == unrelated.pid.as_raw_nonzero().get())
        .expect("the unrelated process is actually live");
    probe.bind(root, target.pid);
    probe.wait_for_ordinary_discovery();
    assert!(
        !expired.exists() && !unrelated_expired.exists(),
        "setup cannot outlive either child"
    );
    std::fs::write(&release, b"release").expect("the root may now exit naturally");

    let ended_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match events.next().now_or_never() {
            Some(Some(Ok(TerminalEvent::Ended(status)))) => {
                assert_eq!(status, ExitStatus::Code(0), "the root really exited naturally");
                break;
            }
            Some(Some(Err(error))) => panic!("natural completion failed: {error}"),
            Some(None) => panic!("events ended without Ended"),
            _ => {}
        }
        assert!(
            Instant::now() < ended_deadline,
            "the real natural completion never published Ended"
        );
        thread::sleep(CLOSE_POLL_INTERVAL);
    }
    probe.assert_exercised();
    assert!(matches!(
        block_on(handle.0.write(b"x")),
        Err(TerminalSessionError::Ended)
    ));
    block_on(handle.0.close(Duration::from_millis(400)));

    let after_end = std::fs::metadata(&heartbeat)
        .expect("the target heartbeat exists")
        .len();
    let unrelated_before = std::fs::metadata(&unrelated_heartbeat)
        .expect("the unrelated heartbeat exists")
        .len();
    thread::sleep(Duration::from_millis(100));
    let still_writing = std::fs::metadata(&heartbeat)
        .expect("the target heartbeat persists")
        .len()
        > after_end;
    let unrelated_writing = std::fs::metadata(&unrelated_heartbeat)
        .expect("the unrelated heartbeat persists")
        .len()
        > unrelated_before;
    let gone_deadline = Instant::now() + Duration::from_secs(1);
    let gone = loop {
        match rustix::process::test_kill_process(target.pid) {
            Err(Errno::SRCH) => break true,
            // Killed, and waiting on whatever reaps orphans here.
            Ok(())
                if ended_or_awaiting_another_reaper(
                    ProcessId::new(target.pid.as_raw_nonzero().get()).expect("a positive process id"),
                ) =>
            {
                break true;
            }
            Ok(()) => {}
            Err(error) => panic!("target disappearance is not proven: {error}"),
        }
        if Instant::now() >= gone_deadline {
            break false;
        }
        thread::sleep(CLOSE_POLL_INTERVAL);
    };
    let unrelated_table =
        crate::process_lineage::NativeProcessLineage::snapshot().expect("the unrelated live identity is readable");
    let unrelated_alive = unrelated_table
        .iter()
        .any(|entry| same_process(entry, &unrelated_entry));
    eprintln!(
        "natural cleanup outcomes: target_writing={still_writing}, target_gone={gone}, unrelated_writing={unrelated_writing}, unrelated_same_identity={unrelated_alive}"
    );
    assert!(!expired.exists(), "target self-expiry cannot count as cleanup");
    assert!(!unrelated_expired.exists(), "the unrelated fixture must remain live");
    assert!(
        unrelated_writing && unrelated_alive,
        "natural cleanup must preserve the unrelated real process"
    );
    assert!(
        !still_writing,
        "Ended was published while the already tracked detached child still wrote its heartbeat"
    );
    assert!(gone, "natural completion left its detached descendant behind");
    probe.assert_recovered();
    drop(target);
    drop(unrelated);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeaderExit {
    OnTermination,
    PausedAfterReadiness,
    Naturally,
    NaturallyWithoutSubscriber,
    DetachedOnTermination,
    DetachedNaturally,
    DetachedWithoutTerminal,
    DetachedMany,
    DetachedNonleaderThread,
    ConfirmationSnapshotOmission,
}

fn run_descendant_close_scenario(leader_exit: LeaderExit) {
    run_descendant_close_scenario_with_omission(leader_exit, confirmation_snapshot_test::Omission::Signal);
}

fn run_descendant_close_scenario_with_omission(
    leader_exit: LeaderExit,
    omission: confirmation_snapshot_test::Omission,
) {
    struct OwnedDescendant {
        pid: rustix::process::Pid,
        token: trogonai_harness_types::process_token::ProcessInstanceToken,
        child: Option<std::process::Child>,
    }

    impl Drop for OwnedDescendant {
        fn drop(&mut self) {
            let _ =
                crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled())
                    .signal_process(&self.pid.as_raw_nonzero().get().to_string(), &self.token);
            if let Some(child) = &mut self.child {
                let _ = child.wait();
            }
        }
    }

    let scratch = crate::scratch::TempTree::new("terminal-close-descendant");
    let ready = scratch.path("descendant.pid");
    let heartbeat = scratch.path("heartbeat");
    let readiness_barrier = scratch.path("readiness-barrier");
    if leader_exit == LeaderExit::PausedAfterReadiness {
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&readiness_barrier)
                .status()
                .expect("the readiness barrier can be created")
                .success()
        );
    }
    let detached = matches!(
        leader_exit,
        LeaderExit::DetachedOnTermination
            | LeaderExit::DetachedNaturally
            | LeaderExit::DetachedWithoutTerminal
            | LeaderExit::DetachedMany
            | LeaderExit::DetachedNonleaderThread
            | LeaderExit::ConfirmationSnapshotOmission
    );
    let naturally = !matches!(
        leader_exit,
        LeaderExit::OnTermination
            | LeaderExit::PausedAfterReadiness
            | LeaderExit::DetachedOnTermination
            | LeaderExit::DetachedMany
            | LeaderExit::DetachedNonleaderThread
            | LeaderExit::ConfirmationSnapshotOmission
    );
    let unrelated_heartbeat = scratch.path("unrelated-heartbeat");
    let unrelated = detached.then(|| {
        let child = std::process::Command::new(std::env::current_exe().expect("the test executable"))
            .args([
                "--exact",
                "terminal_session::tests::detached_terminal_descendant",
                "--nocapture",
            ])
            .env(
                "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY",
                scratch.path("unrelated.pid"),
            )
            .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT", &unrelated_heartbeat)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("an unrelated process can start");
        let pid = rustix::process::Pid::from_raw(i32::try_from(child.id()).expect("a positive process id"))
            .expect("the unrelated child has a positive process id");
        let token =
            crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled())
                .capture_token(&child.id().to_string())
                .expect("the unrelated process has a checked identity");
        OwnedDescendant {
            pid,
            token,
            child: Some(child),
        }
    });
    // The leader leads the terminal's session, so its exit hangs up the process
    // group its descendant shares. The shell descendants ignore hangups as well
    // as termination, leaving close() a live process that only a kill ends.
    let script = if leader_exit == LeaderExit::DetachedNonleaderThread {
        "\"$3\" --exact terminal_session::tests::nonleader_terminal_parent --nocapture & trap 'exit 0' TERM; wait"
    } else if leader_exit == LeaderExit::DetachedMany {
        "for n in '' .1 .2 .3; do TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY=\"$1$n\" TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT=\"$2$n\" \"$3\" --exact terminal_session::tests::detached_terminal_descendant --nocapture & done; trap 'exit 0' TERM; wait"
    } else if leader_exit == LeaderExit::DetachedWithoutTerminal {
        "\"$3\" --exact terminal_session::tests::detached_terminal_descendant --nocapture </dev/null >/dev/null 2>&1 & while [ ! -s \"$1\" ]; do sleep 0.01; done; sleep 0.2; exit 0"
    } else if detached && naturally {
        "\"$3\" --exact terminal_session::tests::detached_terminal_descendant --nocapture & while [ ! -s \"$1\" ]; do sleep 0.01; done; sleep 0.2; exit 0"
    } else if detached {
        "\"$3\" --exact terminal_session::tests::detached_terminal_descendant --nocapture & trap 'exit 0' TERM; wait"
    } else if naturally {
        "sh -c 'trap \"\" HUP TERM; printf x >>\"$2\" || exit 1; printf %s \"$$\" >\"$1\"; \
         for n in $(seq 1 200); do printf x >>\"$2\"; printf .; sleep 0.02; done' \
         child \"$1\" \"$2\" & while [ ! -s \"$1\" ]; do sleep 0.01; done; exit 0"
    } else {
        "sh -c 'trap \"\" HUP TERM; printf x >>\"$2\" || exit 1; printf %s \"$$\" >\"$1\"; \
         if [ -n \"$3\" ]; then IFS= read -r line <\"$3\"; fi; \
         for n in $(seq 1 200); do printf x >>\"$2\"; printf .; sleep 0.02; done' \
         child \"$1\" \"$2\" \"$4\" & trap 'exit 0' TERM; wait"
    };
    let mut command = trogonai_harness_host::Command::new("sh")
        .arg("-c")
        .arg(script)
        .arg("leader")
        .arg(ready.to_string_lossy())
        .arg(heartbeat.to_string_lossy())
        .arg(
            std::env::current_exe()
                .expect("the fixture can re-execute itself")
                .to_string_lossy(),
        )
        .arg(if leader_exit == LeaderExit::PausedAfterReadiness {
            readiness_barrier.to_string_lossy()
        } else {
            "".into()
        });
    if detached {
        command.env.insert(
            "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY".to_owned(),
            ready.to_string_lossy().into_owned(),
        );
        command.env.insert(
            "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT".to_owned(),
            heartbeat.to_string_lossy().into_owned(),
        );
    }
    let launch = TerminalLaunch::bare(command, TerminalSize::new(24, 80));
    let mut handle =
        block_on(NativeTerminalSessions::new().open(launch)).expect("the terminal can start its owned shell");
    let mut output = handle.events().expect("terminal events have one subscriber");
    let leader_pid = block_on(async {
        while let Some(event) = std::future::poll_fn(|cx| output.as_mut().poll_next(cx)).await {
            if let Ok(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(pid))) = event {
                return pid;
            }
        }
        panic!("the terminal never reported its command's process id");
    });
    let mut output = (leader_exit != LeaderExit::NaturallyWithoutSubscriber).then_some(output);
    let ready_deadline = Instant::now() + Duration::from_secs(2);
    let descendant = loop {
        if let Ok(pid) = std::fs::read_to_string(&ready)
            && let Ok(pid) = pid.parse()
            && let Some(pid) = rustix::process::Pid::from_raw(pid)
        {
            let token =
                crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled())
                    .capture_token(&pid.as_raw_nonzero().get().to_string())
                    .expect("the bounded descendant's process instance can be observed");
            break OwnedDescendant {
                pid,
                token,
                child: None,
            };
        }
        assert!(Instant::now() < ready_deadline, "descendant never readied");
        thread::sleep(Duration::from_millis(10));
    };
    let mut siblings = Vec::new();
    if leader_exit == LeaderExit::DetachedMany {
        for index in 1..4 {
            let ready = scratch.path(&format!("descendant.pid.{index}"));
            let heartbeat = scratch.path(&format!("heartbeat.{index}"));
            let deadline = Instant::now() + Duration::from_secs(2);
            let pid = loop {
                if let Ok(pid) = std::fs::read_to_string(&ready)
                    && let Ok(pid) = pid.parse()
                    && let Some(pid) = rustix::process::Pid::from_raw(pid)
                    && std::fs::metadata(&heartbeat).is_ok()
                {
                    break pid;
                }
                assert!(Instant::now() < deadline, "an owned sibling must actually start");
                thread::sleep(Duration::from_millis(10));
            };
            let token =
                crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled())
                    .capture_token(&pid.as_raw_nonzero().get().to_string())
                    .expect("the sibling has a checked process identity");
            siblings.push((
                OwnedDescendant {
                    pid,
                    token,
                    child: None,
                },
                heartbeat,
            ));
        }
    }

    if naturally {
        thread::sleep(Duration::from_millis(500));
        let leader_pid =
            rustix::process::Pid::from_raw(leader_pid.get()).expect("the command reported a positive process id");
        let natural_exit = match rustix::process::waitid(
            rustix::process::WaitId::Pid(leader_pid),
            rustix::process::WaitIdOptions::EXITED
                | rustix::process::WaitIdOptions::NOHANG
                | rustix::process::WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(status)) => status.exit_status() == Some(0),
            Err(Errno::CHILD) => true,
            Ok(None) => false,
            Err(error) => panic!("the leader's completion could not be observed: {error}"),
        };
        assert!(natural_exit, "the leader had not exited before close was called");
    }

    if leader_exit == LeaderExit::DetachedWithoutTerminal {
        let events = output.as_mut().expect("the completion observer remains present");
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(Some(Ok(TerminalEvent::Ended(status)))) = events.next().now_or_never() {
                assert_eq!(status, ExitStatus::Code(0));
                break;
            }
            if Instant::now() >= deadline {
                panic!("the naturally exited terminal must publish completion");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    let heartbeat_at_readiness = std::fs::metadata(&heartbeat).is_ok_and(|file| file.len() > 0);
    let confirmation_probe = (leader_exit == LeaderExit::ConfirmationSnapshotOmission)
        .then(|| confirmation_snapshot_test::arm(leader_pid, descendant.pid, omission));
    let close_started = Instant::now();
    block_on(handle.close(Duration::from_millis(400)));
    let close_elapsed = close_started.elapsed();
    if let Some(probe) = &confirmation_probe {
        probe.assert_exercised();
    }
    if leader_exit == LeaderExit::PausedAfterReadiness {
        assert!(
            heartbeat_at_readiness,
            "descendant readiness must include its first heartbeat"
        );
    }
    let sibling_lengths: Vec<_> = siblings
        .iter()
        .map(|(_, heartbeat)| std::fs::metadata(heartbeat).expect("the sibling heartbeat").len())
        .collect();
    let unrelated_before = unrelated.as_ref().map(|_| {
        std::fs::metadata(&unrelated_heartbeat)
            .expect("the unrelated process wrote its heartbeat")
            .len()
    });
    let after_close = std::fs::metadata(&heartbeat)
        .expect("the descendant wrote its heartbeat")
        .len();
    thread::sleep(Duration::from_millis(100));
    let still_writing = std::fs::metadata(&heartbeat)
        .expect("the heartbeat remains inspectable")
        .len()
        > after_close;
    let gone_deadline = Instant::now() + Duration::from_secs(1);
    let ended = |pid: rustix::process::Pid| {
        ended_or_awaiting_another_reaper(ProcessId::new(pid.as_raw_nonzero().get()).expect("a positive process id"))
    };
    let gone = loop {
        if ended(descendant.pid) {
            break true;
        }
        if Instant::now() >= gone_deadline {
            break false;
        }
        thread::sleep(Duration::from_millis(10));
    };
    drop(descendant);
    assert!(
        !still_writing,
        "terminal close returned while its TERM-ignoring descendant was still running"
    );
    assert!(gone, "terminal close left its descendant process behind");
    for ((sibling, heartbeat), length) in siblings.iter().zip(sibling_lengths) {
        assert_eq!(
            length,
            std::fs::metadata(heartbeat)
                .expect("the sibling heartbeat persists")
                .len(),
            "an owned sibling survived terminal close"
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        while !ended(sibling.pid) {
            assert!(Instant::now() < deadline, "an owned sibling remains after close");
            thread::sleep(Duration::from_millis(10));
        }
    }
    if leader_exit == LeaderExit::DetachedMany {
        assert!(
            close_elapsed < Duration::from_millis(1_400),
            "siblings must share the 400ms grace, observed {close_elapsed:?}"
        );
    }
    if let Some(before) = unrelated_before {
        assert!(
            std::fs::metadata(&unrelated_heartbeat)
                .expect("the unrelated heartbeat remains inspectable")
                .len()
                > before,
            "terminal cleanup must preserve an unrelated process"
        );
    }
}

struct RootSelectorProbeState {
    child: Mutex<Option<std::sync::Weak<Mutex<TerminalChild>>>>,
}

thread_local! {
    static ROOT_SELECTOR_PROBE: std::cell::RefCell<Option<Arc<RootSelectorProbeState>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn observe_root_selector_child(child: &Arc<Mutex<TerminalChild>>) {
    ROOT_SELECTOR_PROBE.with(|slot| {
        if let Some(probe) = slot.borrow().as_ref() {
            let mut recorded = probe.child.lock().unwrap();
            assert!(recorded.is_none(), "the root-selector probe observes one public open");
            *recorded = Some(Arc::downgrade(child));
        }
    });
}

pub(in crate::terminal_session) struct RootSelectorProbe {
    state: Arc<RootSelectorProbeState>,
}

impl RootSelectorProbe {
    pub(in crate::terminal_session) fn new() -> Self {
        let state = Arc::new(RootSelectorProbeState {
            child: Mutex::new(None),
        });
        ROOT_SELECTOR_PROBE.with(|slot| {
            assert!(
                slot.borrow().is_none(),
                "one explicitly armed root-selector probe per test thread"
            );
            *slot.borrow_mut() = Some(state.clone());
        });
        Self { state }
    }

    pub(in crate::terminal_session) fn child(&self) -> Arc<Mutex<TerminalChild>> {
        self.state
            .child
            .lock()
            .unwrap()
            .as_ref()
            .expect("the actual public open must publish its weak observation")
            .upgrade()
            .expect("the public handle still owns the child state")
    }
}

impl Drop for RootSelectorProbe {
    fn drop(&mut self) {
        ROOT_SELECTOR_PROBE.with(|slot| {
            if slot
                .borrow()
                .as_ref()
                .is_some_and(|state| Arc::ptr_eq(state, &self.state))
            {
                slot.borrow_mut().take();
            }
        });
    }
}

#[test]
fn public_zero_grace_close_clears_root_discovery_selector_after_actual_reap() {
    let probe = RootSelectorProbe::new();
    let launch = TerminalLaunch::bare(
        trogonai_harness_host::Command::new("sh")
            .arg("-c")
            .arg("printf 'ROOT_SELECTOR_READY\\n'; exec sleep 60"),
        TerminalSize::new(24, 80),
    );
    let mut handle = ClosingTerminal(block_on(NativeTerminalSessions::new().open(launch)).unwrap());
    let mut events = handle.0.events().unwrap();
    let mut pid = None;
    let mut bytes = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match events.next().now_or_never() {
            Some(Some(Ok(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(found))))) => pid = Some(found),
            Some(Some(Ok(TerminalEvent::Output(output)))) => bytes.extend(output),
            Some(Some(Ok(TerminalEvent::Ended(_)))) | Some(None) => {
                panic!("root ended before public readiness")
            }
            Some(Some(Err(error))) => panic!("public root readiness failed: {error}"),
            _ => (),
        }
        if pid.is_some()
            && bytes
                .windows(b"ROOT_SELECTOR_READY".len())
                .any(|part| part == b"ROOT_SELECTOR_READY")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the real root must announce public readiness"
        );
        thread::sleep(Duration::from_millis(10));
    }
    drop(events);
    let pid = pid.unwrap();
    let processes =
        crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled());
    let token = processes.capture_token(&pid.to_string()).unwrap();
    assert_eq!(
        processes.match_token(&pid.to_string(), &token),
        TokenMatch::Matched,
        "the original root identity must actually exist before public close"
    );
    let before = {
        let owner = probe.child();
        let state = owner.lock().unwrap();
        assert!(state.status.is_none(), "readiness must precede root completion");
        state.descendants.root
    };
    assert_eq!(
        before,
        Some(pid),
        "the original numeric root selector must actually be armed"
    );

    block_on(handle.0.close(Duration::ZERO));

    let native_pid = rustix::process::Pid::from_raw(pid.get()).unwrap();
    let reap_receipt = rustix::process::waitid(
        rustix::process::WaitId::Pid(native_pid),
        rustix::process::WaitIdOptions::EXITED
            | rustix::process::WaitIdOptions::NOHANG
            | rustix::process::WaitIdOptions::NOWAIT,
    );
    assert!(
        matches!(reap_receipt, Err(Errno::CHILD)),
        "public close must already have reaped the owned child; observer must never perform that reap"
    );
    let original_after = processes.match_token(&pid.to_string(), &token);
    assert!(
        matches!(original_after, TokenMatch::Missing | TokenMatch::Mismatched),
        "the exact original root instance must be gone after public close"
    );
    let (status_after, selector_after) = {
        let owner = probe.child();
        let state = owner.lock().unwrap();
        (state.status, state.descendants.root)
    };
    assert!(
        status_after.is_some(),
        "public close must publish the completed owned-child status"
    );
    println!(
        "{}",
        serde_json::json!({"scenario":"public-zero-grace-root-selector-after-reap",
        "root_pid":pid.get(),"root_instance":token.as_str(),"selector_before":before.map(ProcessId::get),
        "selector_after":selector_after.map(ProcessId::get),"status_after":format!("{status_after:?}"),
        "nonreaping_waitid":"ECHILD","original_instance_after":format!("{original_after:?}"),
        "requested_grace_ms":0})
    );
    assert_eq!(
        selector_after, None,
        "successful public zero-grace close must clear its numeric root discovery selector after actual reaping"
    );
}

#[test]
fn public_natural_completion_clears_root_discovery_selector_after_actual_reap() {
    let probe = RootSelectorProbe::new();
    let launch = TerminalLaunch::bare(
        trogonai_harness_host::Command::new("sh")
            .arg("-c")
            .arg("printf 'ROOT_SELECTOR_NATURAL\\n'; exit 0"),
        TerminalSize::new(24, 80),
    );
    let mut handle = ClosingTerminal(block_on(NativeTerminalSessions::new().open(launch)).unwrap());
    let mut events = handle.0.events().unwrap();
    let mut pid = None;
    let mut bytes = Vec::new();
    let mut ended = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !ended {
        match events.next().now_or_never() {
            Some(Some(Ok(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(found))))) => pid = Some(found),
            Some(Some(Ok(TerminalEvent::Output(output)))) => bytes.extend(output),
            Some(Some(Ok(TerminalEvent::Ended(status)))) => {
                assert_eq!(status, ExitStatus::Code(0), "the real control command must succeed");
                ended = true;
            }
            Some(Some(Err(error))) => panic!("natural public control failed: {error}"),
            Some(None) => panic!("natural public control closed before publishing completion"),
            _ => (),
        }
        assert!(
            Instant::now() < deadline,
            "natural public control must actually complete"
        );
        if !ended {
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(
        bytes
            .windows(b"ROOT_SELECTOR_NATURAL".len())
            .any(|part| part == b"ROOT_SELECTOR_NATURAL"),
        "the public control must preserve its actual output before completion"
    );
    let pid = pid.expect("public lifecycle must identify the natural root");
    let native_pid = rustix::process::Pid::from_raw(pid.get()).unwrap();
    let reap_receipt = rustix::process::waitid(
        rustix::process::WaitId::Pid(native_pid),
        rustix::process::WaitIdOptions::EXITED
            | rustix::process::WaitIdOptions::NOHANG
            | rustix::process::WaitIdOptions::NOWAIT,
    );
    assert!(
        matches!(reap_receipt, Err(Errno::CHILD)),
        "natural public completion must reap before publishing completion"
    );
    let (owned_pid, status_after, selector_after) = {
        let owner = probe.child();
        let state = owner.lock().unwrap();
        (state.child.id(), state.status, state.descendants.root)
    };
    assert_eq!(
        owned_pid,
        u32::try_from(pid.get()).unwrap(),
        "weak probe must name the same public root"
    );
    assert!(
        status_after.is_some(),
        "natural completion must retain its actual completed status"
    );
    println!(
        "{}",
        serde_json::json!({"scenario":"public-natural-root-selector-after-reap",
        "root_pid":pid.get(),"selector_after":selector_after.map(ProcessId::get),
        "status_after":format!("{status_after:?}"),"nonreaping_waitid":"ECHILD"})
    );
    assert_eq!(
        selector_after, None,
        "natural public reaping must clear the numeric discovery selector"
    );
}

#[test]
fn public_graceful_close_does_not_signal_a_numeric_group_after_actual_root_reap() {
    const GRACE: Duration = Duration::from_secs(2);
    let launch = TerminalLaunch::bare(
        trogonai_harness_host::Command::new("sh").arg("-c").arg(
            r#"trap '' TERM; printf 'GROUP_REAP_READY\n'; IFS= read -r release; [ "$release" = close-now ] || exit 92; printf 'GROUP_ROOT_RELEASED\n'; exit 0"#
        ), TerminalSize::new(24,80),
    );
    let mut handle = ClosingTerminal(block_on(NativeTerminalSessions::new().open(launch)).unwrap());
    let mut events = handle.0.events().unwrap();
    let mut pid = None;
    let mut output = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match events.next().now_or_never() {
            Some(Some(Ok(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(found))))) => pid = Some(found),
            Some(Some(Ok(TerminalEvent::Output(bytes)))) => output.extend(bytes),
            Some(Some(Ok(TerminalEvent::Ended(_)))) | Some(None) => {
                panic!("group-order root ended before real public readiness")
            }
            Some(Some(Err(error))) => panic!("group-order public readiness failed: {error}"),
            _ => (),
        }
        if pid.is_some()
            && output
                .windows(b"GROUP_REAP_READY".len())
                .any(|part| part == b"GROUP_REAP_READY")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "group-order root must announce actual public readiness"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let pid = pid.unwrap();
    let processes =
        crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled());
    let token = processes.capture_token(&pid.to_string()).unwrap();
    assert_eq!(
        processes.match_token(&pid.to_string(), &token),
        TokenMatch::Matched,
        "the original root instance must exist before public close"
    );
    let observation = group_order_probe::Scope::new(pid, token.clone());
    let mut closing = handle.0.close(GRACE);
    assert!(
        closing
            .as_mut()
            .poll(&mut std::task::Context::from_waker(futures_util::task::noop_waker_ref()))
            .is_pending(),
        "public close must start before the input driver waits for its actual Asked syscall"
    );
    let release = block_on(async {
        let release_after_asked = async {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !observation.asked_completed() {
                if Instant::now() >= deadline {
                    return Err("actual successful Asked syscall was not observed".to_owned());
                }
                thread::sleep(Duration::from_millis(10));
            }
            handle
                .0
                .write(b"close-now\n")
                .await
                .map_err(|error| format!("public release write failed: {error}"))
        };
        let (_, release) = futures_util::future::join(closing, release_after_asked).await;
        release
    });
    let trace = observation.finish();
    println!(
        "{}",
        serde_json::json!({"scenario":"public-group-order-raw-observation",
        "root_pid":pid.get(),"root_instance":token.as_str(),"public_input_release":format!("{release:?}"),
        "actual_calls":&trace})
    );
    release.expect("public input release must follow the actual successful Asked group syscall");
    let deadline = Instant::now() + Duration::from_secs(2);
    let completed_status = loop {
        match events.next().now_or_never() {
            Some(Some(Ok(TerminalEvent::Output(bytes)))) => output.extend(bytes),
            Some(Some(Ok(TerminalEvent::Ended(status)))) => break status,
            Some(Some(Err(error))) => panic!("public close event failed: {error}"),
            Some(None) => panic!("public events closed before actual Ended status"),
            _ => (),
        }
        assert!(
            Instant::now() < deadline,
            "public graceful root completion must actually be observed"
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        completed_status,
        ExitStatus::Code(0),
        "the root must exit normally from public input during grace, not be KILLed at timeout"
    );
    assert!(
        output
            .windows(b"GROUP_ROOT_RELEASED".len())
            .any(|part| part == b"GROUP_ROOT_RELEASED"),
        "the actual root must acknowledge its public input release"
    );
    let native_pid = rustix::process::Pid::from_raw(pid.get()).unwrap();
    let native_reaped = rustix::process::waitid(
        rustix::process::WaitId::Pid(native_pid),
        rustix::process::WaitIdOptions::EXITED
            | rustix::process::WaitIdOptions::NOHANG
            | rustix::process::WaitIdOptions::NOWAIT,
    );
    assert!(
        matches!(native_reaped, Err(Errno::CHILD)),
        "original root must actually be reaped without observer doing the reap"
    );
    let original_after = processes.match_token(&pid.to_string(), &token);
    assert!(
        matches!(original_after, TokenMatch::Missing | TokenMatch::Mismatched),
        "original root instance must be gone"
    );
    assert_eq!(
        trace["dropped"], 0,
        "no ordering conclusion is valid with dropped observations"
    );
    assert_eq!(
        trace["before_count"], trace["completed_count"],
        "every observed actual group call must return a recorded result"
    );
    let calls = trace["events"].as_array().unwrap();
    assert_eq!(
        trace["completed_count"].as_u64().unwrap(),
        u64::try_from(calls.len()).unwrap(),
        "recorded real syscall results must be complete"
    );
    assert!(
        calls.iter().any(|call| call["signal"] == "TERM"
            && call["call_ok"] == true
            && call["before_actual_syscall"]["kind"] == "no_exited_child"),
        "the actual successful Asked signal must precede the controlled natural exit"
    );
    assert_eq!(
        trace["actual_poll_reap"]["proof"]["kind"], "ECHILD",
        "the real grace-loop poll must actually reap the root; blocking tail wait is not this premise"
    );
    let actual_reap_ns = trace["actual_poll_reap"]["query_ended_ns"].as_u64().unwrap();
    let asked_precedes_reap = calls.iter().any(|call| {
        call["signal"] == "TERM"
            && call["call_ok"] == true
            && call["syscall_returned_ns"].as_u64().unwrap() < actual_reap_ns
    });
    assert!(
        asked_precedes_reap,
        "actual successful Asked call must precede the positive poll reap receipt"
    );
    let late: Vec<_> = calls
        .iter()
        .filter(|call| {
            call["before_actual_syscall"]["actual_reap_proof"] == true
                || call["query_started_ns"].as_u64().unwrap() >= actual_reap_ns
        })
        .cloned()
        .collect();
    println!(
        "{}",
        serde_json::json!({"scenario":"public-graceful-group-order-after-reap","root_pid":pid.get(),
        "root_instance":token.as_str(),"public_status":format!("{completed_status:?}"),"nonreaping_waitid":"ECHILD",
        "original_instance_after":format!("{original_after:?}"),"requested_grace_ms":GRACE.as_millis(),
        "actual_calls":trace,"calls_after_actual_reap":late})
    );
    assert!(
        late.is_empty(),
        "public close must never issue a numeric group signal after actual root reaping"
    );
}
