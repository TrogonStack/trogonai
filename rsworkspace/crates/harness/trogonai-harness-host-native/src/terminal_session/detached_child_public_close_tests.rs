//! Public zero-grace close when a real child has left the root process group
//! and has not been adopted yet.
//!
//! The supervisor holds the child mutex, with a process table captured before
//! the child exists, until the close worker is blocked on that same mutex.
//! Releasing the gate lets the supervisor apply only that earlier table, then
//! the waiting close runs. Its kill refresh is the first later discovery.
//! If close discovers the child before killing the root, no reparenting wait
//! is imposed, so cleanup can satisfy the same assertion after a repair.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use trogon_std::env::{ReadEnv as _, SystemEnv};

use futures_executor::block_on;
use trogonai_harness_host::background_process::BackgroundProcesses as _;
use trogonai_harness_host::process_lineage::ProcessId;
use trogonai_harness_host::terminal_session::{
    TerminalEvent, TerminalLaunch, TerminalLifecycle, TerminalSessions as _, TerminalSize,
};
use trogonai_harness_types::process_token::{ProcessInstanceToken, TokenMatch};

use super::confirmation_snapshot_test;
use super::tests::{OwnerGateControl, RootSelectorProbe, ended_or_awaiting_another_reaper};
use super::{NativeTerminalSessions, TerminalChild, TerminalDescendants};
use futures_util::{FutureExt as _, StreamExt as _};
use std::io::Write as _;

thread_local! {
    static ARMED: RefCell<Option<Arc<Discovery>>> = const { RefCell::new(None) };
    static ACTIVE: RefCell<Option<Arc<Discovery>>> = const { RefCell::new(None) };
}

pub(super) struct Discovery {
    target: ProcessId,
    entry_known: Mutex<Option<Vec<ProcessId>>>,
    before_refresh_known: Mutex<Option<Vec<ProcessId>>>,
    refreshes: AtomicUsize,
    foreign_parent: Mutex<Option<Option<ProcessId>>>,
    vanished_before_foreign_parent: AtomicBool,
    reparent_timed_out: AtomicBool,
    discovered_before_group_kill: AtomicBool,
}

pub(super) struct ActiveDiscovery {
    _active: Arc<Discovery>,
}

impl Drop for ActiveDiscovery {
    fn drop(&mut self) {
        ACTIVE.with(|slot| slot.borrow_mut().take());
    }
}

pub(super) fn take() -> Option<Arc<Discovery>> {
    ARMED.with(|slot| slot.borrow_mut().take())
}

pub(super) fn activate(discovery: Option<Arc<Discovery>>) -> Option<ActiveDiscovery> {
    let discovery = discovery?;
    ACTIVE.with(|slot| {
        assert!(slot.borrow().is_none(), "one detached-discovery probe per close worker");
        *slot.borrow_mut() = Some(Arc::clone(&discovery));
    });
    Some(ActiveDiscovery { _active: discovery })
}

pub(super) fn note_close_entry(child: &TerminalChild) {
    let Some(discovery) = current() else {
        return;
    };
    let known = child
        .descendants
        .processes
        .iter()
        .skip(1)
        .map(|entry| entry.pid)
        .collect();
    *discovery.entry_known.lock().expect("discovery poisoned") = Some(known);
}

pub(super) fn note_tracked_before_refresh(descendants: &TerminalDescendants) {
    let Some(discovery) = current() else {
        return;
    };
    let known = descendants.processes.iter().skip(1).map(|entry| entry.pid).collect();
    let mut recorded = discovery.before_refresh_known.lock().expect("discovery poisoned");
    if recorded.is_none() {
        *recorded = Some(known);
    }
    drop(recorded);
    discovery.refreshes.fetch_add(1, Ordering::SeqCst);
}

fn current() -> Option<Arc<Discovery>> {
    ACTIVE.with(|slot| slot.borrow().clone())
}

pub(super) fn after_root_group_kill(child: &TerminalChild) {
    let Some(discovery) = current() else {
        return;
    };
    if child
        .descendants
        .processes
        .iter()
        .skip(1)
        .any(|entry| entry.pid == discovery.target)
    {
        discovery.discovered_before_group_kill.store(true, Ordering::SeqCst);
        return;
    }
    let Some(root) = child.descendants.root else {
        return;
    };
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        if let Ok(table) = crate::process_lineage::NativeProcessLineage::snapshot() {
            match table.iter().find(|entry| entry.pid == discovery.target) {
                Some(entry) if entry.parent != Some(root) => {
                    *discovery.foreign_parent.lock().expect("discovery poisoned") = Some(entry.parent);
                    return;
                }
                None => {
                    discovery.vanished_before_foreign_parent.store(true, Ordering::SeqCst);
                    return;
                }
                Some(_) => {}
            }
        }
        if Instant::now() >= deadline {
            discovery.reparent_timed_out.store(true, Ordering::SeqCst);
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn arm(target: ProcessId) -> Arc<Discovery> {
    let discovery = Arc::new(Discovery {
        target,
        entry_known: Mutex::new(None),
        before_refresh_known: Mutex::new(None),
        refreshes: AtomicUsize::new(0),
        foreign_parent: Mutex::new(None),
        vanished_before_foreign_parent: AtomicBool::new(false),
        reparent_timed_out: AtomicBool::new(false),
        discovered_before_group_kill: AtomicBool::new(false),
    });
    ARMED.with(|slot| {
        assert!(slot.borrow().is_none(), "one detached-discovery arm per thread");
        *slot.borrow_mut() = Some(Arc::clone(&discovery));
    });
    discovery
}

struct TokenChild {
    pid: ProcessId,
    token: ProcessInstanceToken,
    child: Option<std::process::Child>,
}

impl Drop for TokenChild {
    fn drop(&mut self) {
        let _ = crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled())
            .signal_process(&self.pid.get().to_string(), &self.token);
        if let Some(child) = &mut self.child {
            let _ = child.wait();
        }
    }
}

fn assert_not_running(
    processes: &crate::background_process::NativeBackgroundProcesses,
    entry: &trogonai_harness_host::ProcessEntry,
    token: &ProcessInstanceToken,
    role: &str,
) {
    let actual = processes.match_token(&entry.pid.get().to_string(), token);
    #[cfg(target_os = "linux")]
    {
        assert!(
            matches!(actual, TokenMatch::Matched | TokenMatch::Missing),
            "the {role} identity is unproved after public close: {actual:?}"
        );
        match std::fs::read_to_string(format!("/proc/{}/stat", entry.pid.get())) {
            Ok(stat) => {
                // Linux retains a killed child's start identity until its new
                // parent reaps it. Require Z with no other threads still exiting.
                assert_eq!(actual, TokenMatch::Matched, "the {role} identity changed");
                assert!(
                    same_linux_zombie(&stat, entry),
                    "the {role} remained running or its exit is unproved after public close: {actual:?}, stat={stat:?}"
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("the {role} state is unreadable after public close: {error}"),
        }
    }
    #[cfg(not(target_os = "linux"))]
    assert!(
        matches!(actual, TokenMatch::Missing | TokenMatch::Mismatched),
        "the {role} remained running after public close returned: {actual:?}"
    );
}

#[cfg(target_os = "linux")]
fn same_linux_zombie(stat: &str, expected: &trogonai_harness_host::ProcessEntry) -> bool {
    let Some((pid, _)) = stat.split_once(' ') else {
        return false;
    };
    if pid.parse::<i32>().ok() != Some(expected.pid.get()) {
        return false;
    }
    let Some(close) = stat.rfind(')') else {
        return false;
    };
    let mut fields = stat[close + 1..].split_whitespace();
    if fields.next() != Some("Z") {
        return false;
    }
    if fields.nth(16).and_then(|threads| threads.parse::<u64>().ok()) != Some(1) {
        return false;
    }
    fields
        .nth(1)
        .and_then(|ticks| ticks.parse::<u64>().ok())
        .is_some_and(|ticks| expected.identity == trogonai_harness_host::ProcessIdentity::StartedAt(ticks))
}

#[cfg(target_os = "linux")]
#[test]
fn linux_zombie_exit_requires_the_exact_pid_birth_and_terminal_state() {
    let pid = ProcessId::new(i32::try_from(std::process::id()).expect("own pid")).expect("own pid");
    let expected =
        crate::process_lineage::NativeProcessLineage::snapshot_for(&[pid]).expect("own live identity is readable")[0];
    let stat = std::fs::read_to_string("/proc/self/stat").expect("own stat is readable");
    let close = stat.rfind(')').expect("own process name is terminated");
    let state = close + 2;
    assert!(!same_linux_zombie(&stat, &expected), "the test process is live");
    for terminal in ["R", "S", "D", "T", "t", "X", "x", "K", "W", "P", "I", "?"] {
        let mut candidate = stat.clone();
        candidate.replace_range(state..state + 1, terminal);
        assert!(!same_linux_zombie(&candidate, &expected), "state {terminal} is not Z");
    }
    let mut fields = stat[close + 1..].split_whitespace().collect::<Vec<_>>();
    fields[0] = "Z";
    fields[17] = "1";
    let zombie = format!("{} {}", &stat[..=close], fields.join(" "));
    assert!(same_linux_zombie(&zombie, &expected));
    fields[17] = "2";
    let exiting_threads = format!("{} {}", &stat[..=close], fields.join(" "));
    assert!(!same_linux_zombie(&exiting_threads, &expected));
    fields[17] = "unknown";
    let unknown_threads = format!("{} {}", &stat[..=close], fields.join(" "));
    assert!(!same_linux_zombie(&unknown_threads, &expected));
    let mut wrong = expected;
    wrong.pid = ProcessId::new(if pid.get() == 1 { 2 } else { 1 }).expect("different pid");
    assert!(!same_linux_zombie(&zombie, &wrong));
    wrong = expected;
    wrong.identity = trogonai_harness_host::ProcessIdentity::StartedAt(0);
    assert!(!same_linux_zombie(&zombie, &wrong));
    for malformed in ["", "unreadable", &zombie[..state + 1]] {
        assert!(!same_linux_zombie(malformed, &expected));
    }
}

struct ClosingTerminal(Box<dyn trogonai_harness_host::terminal_session::TerminalHandle>);

impl Drop for ClosingTerminal {
    fn drop(&mut self) {
        block_on(self.0.close(Duration::ZERO));
    }
}

fn wait_until(mut ready: impl FnMut() -> bool, message: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !ready() {
        assert!(Instant::now() < deadline, "{message}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore]
fn detached_terminal_ancestor() {
    let ready = SystemEnv
        .var_os("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY")
        .expect("the ancestor ready path is required");
    let heartbeat = SystemEnv
        .var_os("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT")
        .expect("the ancestor heartbeat path is required");
    let child_ready = SystemEnv
        .var_os("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_CHILD_READY")
        .expect("the child ready path is required");
    let child_heartbeat = SystemEnv
        .var_os("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_CHILD_HEARTBEAT")
        .expect("the child heartbeat path is required");
    let release = SystemEnv
        .var_os("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_RELEASE")
        .expect("the ancestor release path is required");
    rustix::process::setsid().expect("the ancestor can leave the root process group");
    let ignored_term = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, ignored_term)
        .expect("the ancestor can ignore termination");
    let ignored_hup = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGHUP, ignored_hup).expect("the ancestor can ignore hangup");
    std::fs::write(&heartbeat, b"x").expect("the ancestor heartbeat can start");
    std::fs::write(&ready, std::process::id().to_string()).expect("the ancestor can announce itself");
    while !std::path::Path::new(&release).exists() {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&heartbeat)
            .expect("the ancestor heartbeat can be opened")
            .write_all(b"x")
            .expect("the ancestor heartbeat can advance");
        thread::sleep(Duration::from_millis(10));
    }
    let mut child = std::process::Command::new(std::env::current_exe().expect("the test executable"))
        .args([
            "--exact",
            "terminal_session::tests::detached_terminal_descendant",
            "--nocapture",
        ])
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY", child_ready)
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT", child_heartbeat)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the ancestor can spawn its real child");
    loop {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&heartbeat)
            .expect("the ancestor heartbeat can be reopened")
            .write_all(b"x")
            .expect("the ancestor heartbeat can advance after spawning");
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the ancestor could not wait for its child: {error}");
            }
        }
    }
}

#[test]
fn zero_grace_public_close_adopts_real_child_first_seen_in_confirmation() {
    let owner_gate = OwnerGateControl::new();
    owner_gate.gate.armed.store(true, Ordering::SeqCst);
    let release_gate = owner_gate.release_guard();
    let root_probe = RootSelectorProbe::new();
    let scratch = crate::scratch::TempTree::new("public-confirmation-late-child");
    let release = scratch.path("release");
    let ancestor_ready = scratch.path("ancestor.pid");
    let ancestor_heartbeat = scratch.path("ancestor-heartbeat");
    let child_ready = scratch.path("child.pid");
    let child_heartbeat = scratch.path("child-heartbeat");
    let unrelated_ready = scratch.path("unrelated.pid");
    let unrelated_heartbeat = scratch.path("unrelated-heartbeat");
    let processes =
        crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled());
    let unrelated_process = std::process::Command::new(std::env::current_exe().expect("the test executable"))
        .args([
            "--exact",
            "terminal_session::tests::detached_terminal_descendant",
            "--nocapture",
        ])
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY", &unrelated_ready)
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT", &unrelated_heartbeat)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("an unrelated process can start");
    let unrelated_token = processes
        .capture_token(&unrelated_process.id().to_string())
        .expect("the unrelated fixture identity was captured");
    let unrelated = TokenChild {
        pid: ProcessId::new(i32::try_from(unrelated_process.id()).expect("a positive pid")).expect("a positive pid"),
        token: unrelated_token,
        child: Some(unrelated_process),
    };
    let mut command = trogonai_harness_host::Command::new("sh")
        .arg("-c")
        .arg(
            "\"$2\" --ignored --exact terminal_session::detached_child_public_close_tests::detached_terminal_ancestor --nocapture & \
             while [ ! -s \"$1\" ]; do sleep 0.01; done; \
             printf 'PUBLIC_ANCESTOR_ROOT_READY\\n'; wait",
        )
        .arg("leader")
        .arg(ancestor_ready.to_string_lossy())
        .arg(std::env::current_exe().expect("the fixture can re-execute itself").to_string_lossy());
    command.env.insert(
        "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY".to_owned(),
        ancestor_ready.to_string_lossy().into_owned(),
    );
    command.env.insert(
        "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT".to_owned(),
        ancestor_heartbeat.to_string_lossy().into_owned(),
    );
    command.env.insert(
        "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_CHILD_READY".to_owned(),
        child_ready.to_string_lossy().into_owned(),
    );
    command.env.insert(
        "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_CHILD_HEARTBEAT".to_owned(),
        child_heartbeat.to_string_lossy().into_owned(),
    );
    command.env.insert(
        "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_RELEASE".to_owned(),
        release.to_string_lossy().into_owned(),
    );
    let launch = TerminalLaunch::bare(command, TerminalSize::new(24, 80));
    let mut handle =
        ClosingTerminal(block_on(NativeTerminalSessions::new().open(launch)).expect("the terminal shell starts"));
    let mut events = handle.0.events().expect("one event subscriber");
    let mut root = None;
    let mut root_output = Vec::new();
    let announced = Instant::now() + Duration::from_secs(2);
    loop {
        match events.next().now_or_never() {
            Some(Some(Ok(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(pid))))) => {
                root = Some(pid);
            }
            Some(Some(Ok(TerminalEvent::Output(bytes)))) => root_output.extend(bytes),
            Some(Some(Ok(TerminalEvent::Ended(_)))) | Some(None) => {
                panic!("root ended before the ancestor gate was held")
            }
            Some(Some(Err(error))) => panic!("public root readiness failed: {error}"),
            _ => {}
        }
        if root.is_some() && owner_gate.gate.entered_at.get().is_some() {
            break;
        }
        assert!(Instant::now() < announced, "the supervisor must hold the owner gate");
        thread::sleep(Duration::from_millis(10));
    }
    drop(events);
    let root = root.expect("CommandStarted named the root");
    std::fs::write(&release, b"go\n").expect("the ancestor may spawn its child");
    let setup_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let ancestor_ready_now = std::fs::read_to_string(&ancestor_ready).is_ok();
        let child_ready_now = std::fs::read_to_string(&child_ready).is_ok();
        let ancestor_heartbeat_now = std::fs::metadata(&ancestor_heartbeat).is_ok_and(|file| file.len() > 0);
        let child_heartbeat_now = std::fs::metadata(&child_heartbeat).is_ok_and(|file| file.len() > 0);
        let unrelated_heartbeat_now = std::fs::metadata(&unrelated_heartbeat).is_ok_and(|file| file.len() > 0);
        if ancestor_ready_now
            && child_ready_now
            && ancestor_heartbeat_now
            && child_heartbeat_now
            && unrelated_heartbeat_now
        {
            break;
        }
        assert!(
            Instant::now() < setup_deadline,
            "fixture setup incomplete: ancestor_ready={ancestor_ready_now}, child_ready={child_ready_now}, ancestor_heartbeat={ancestor_heartbeat_now}, child_heartbeat={child_heartbeat_now}, unrelated_heartbeat={unrelated_heartbeat_now}, root_output={:?}",
            String::from_utf8_lossy(&root_output)
        );
        thread::sleep(Duration::from_millis(10));
    }
    let ancestor_pid = ProcessId::new(
        std::fs::read_to_string(&ancestor_ready)
            .expect("ancestor pid")
            .trim()
            .parse()
            .expect("ancestor pid integer"),
    )
    .expect("ancestor pid");
    let child_pid = ProcessId::new(
        std::fs::read_to_string(&child_ready)
            .expect("child pid")
            .trim()
            .parse()
            .expect("child pid integer"),
    )
    .expect("child pid");
    let root_token = processes
        .capture_token(&root.get().to_string())
        .expect("the root token is captured before close");
    let child_token = processes
        .capture_token(&child_pid.get().to_string())
        .expect("the late child token is captured before close");
    let owned_child = TokenChild {
        pid: child_pid,
        token: child_token.clone(),
        child: None,
    };
    let ancestor_token = processes
        .capture_token(&ancestor_pid.get().to_string())
        .expect("the ancestor token is captured before close");
    let owned_ancestor = TokenChild {
        pid: ancestor_pid,
        token: ancestor_token.clone(),
        child: None,
    };
    let table =
        crate::process_lineage::NativeProcessLineage::snapshot().expect("the real graph is readable before close");
    let root_row = table.iter().find(|entry| entry.pid == root).expect("the root row");
    let ancestor_row = table
        .iter()
        .find(|entry| entry.pid == ancestor_pid)
        .expect("the ancestor row");
    let child_row = table
        .iter()
        .find(|entry| entry.pid == child_pid)
        .expect("the child row");
    assert_eq!(ancestor_row.parent, Some(root));
    assert_eq!(ancestor_row.parent_identity, Some(root_row.identity));
    assert_eq!(child_row.parent, Some(ancestor_pid));
    assert_eq!(child_row.parent_identity, Some(ancestor_row.identity));
    let root_group = rustix::process::getpgid(Some(rustix::process::Pid::from_raw(root.get()).expect("root pid")))
        .expect("root group");
    let ancestor_group = rustix::process::getpgid(Some(
        rustix::process::Pid::from_raw(ancestor_pid.get()).expect("ancestor pid"),
    ))
    .expect("ancestor group");
    let child_group = rustix::process::getpgid(Some(
        rustix::process::Pid::from_raw(child_pid.get()).expect("child pid"),
    ))
    .expect("child group");
    assert_ne!(ancestor_group, root_group, "the ancestor is outside the root group");
    assert_ne!(child_group, root_group, "the child is outside the root group");
    let unrelated_before = std::fs::metadata(&unrelated_heartbeat)
        .expect("unrelated heartbeat")
        .len();
    let probe = confirmation_snapshot_test::arm_public(root, ancestor_pid, child_pid);
    let discovery = arm(child_pid);
    let mut closing = handle.0.close(Duration::ZERO);
    assert!(
        closing
            .as_mut()
            .poll(&mut std::task::Context::from_waker(
                futures_util::task::noop_waker_ref(),
            ))
            .is_pending(),
        "public close must wait on the held owner mutex"
    );
    wait_until(
        || owner_gate.gate.close_waiting_at.get().is_some(),
        "close must block before the pre-confirmation table is released",
    );
    drop(release_gate);
    block_on(closing);
    confirmation_snapshot_test::assert_public_exercised(&probe);
    let entry_known = discovery
        .entry_known
        .lock()
        .expect("discovery poisoned")
        .clone()
        .expect("close entry observation");
    let before_refresh = discovery
        .before_refresh_known
        .lock()
        .expect("discovery poisoned")
        .clone()
        .expect("pre-confirmation refresh observation");
    assert!(entry_known.contains(&ancestor_pid));
    assert!(!entry_known.contains(&child_pid));
    assert!(before_refresh.contains(&ancestor_pid));
    assert!(!before_refresh.contains(&child_pid));
    let (status, adopted) = {
        let owner = root_probe.child();
        let state = owner.lock().expect("child mutex");
        (
            state.status,
            state.descendants.processes.iter().any(|entry| {
                entry.pid == child_row.pid
                    && entry.identity == child_row.identity
                    && entry.parent == Some(ancestor_row.pid)
                    && entry.parent_identity == Some(ancestor_row.identity)
            }),
        )
    };
    assert!(status.is_some(), "public close must publish completion");
    assert_not_running(&processes, child_row, &child_token, "late child");
    assert_not_running(&processes, ancestor_row, &ancestor_token, "ancestor");
    assert!(matches!(
        processes.match_token(&root.get().to_string(), &root_token),
        TokenMatch::Missing | TokenMatch::Mismatched
    ));
    assert!(adopted, "confirmation cleanup must retain the real late child identity");
    assert_eq!(
        processes.match_token(&unrelated.pid.get().to_string(), &unrelated.token),
        TokenMatch::Matched,
        "cleanup must preserve the unrelated process identity",
    );
    wait_until(
        || std::fs::metadata(&unrelated_heartbeat).is_ok_and(|file| file.len() > unrelated_before),
        "cleanup must preserve unrelated heartbeat progress",
    );
    drop(owned_ancestor);
    drop(owned_child);
    drop(unrelated);
}

#[test]
fn zero_grace_public_close_clears_detached_child_first_discovered_during_close() {
    let owner_gate = OwnerGateControl::new();
    owner_gate.gate.armed.store(true, Ordering::SeqCst);
    let release_gate = owner_gate.release_guard();
    let root_probe = RootSelectorProbe::new();
    let scratch = crate::scratch::TempTree::new("detached-child-public-close");
    let release = scratch.path("release");
    let ready = scratch.path("descendant.pid");
    let heartbeat = scratch.path("heartbeat");
    let unrelated_ready = scratch.path("unrelated.pid");
    let unrelated_heartbeat = scratch.path("unrelated-heartbeat");
    let processes =
        crate::background_process::NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled());
    let mut unrelated_process = std::process::Command::new(std::env::current_exe().expect("the test executable"))
        .args([
            "--exact",
            "terminal_session::tests::detached_terminal_descendant",
            "--nocapture",
        ])
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY", &unrelated_ready)
        .env("TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT", &unrelated_heartbeat)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("an unrelated process can start");
    let unrelated_token = match processes.capture_token(&unrelated_process.id().to_string()) {
        Ok(token) => token,
        Err(error) => {
            let _ = unrelated_process.kill();
            let _ = unrelated_process.wait();
            panic!("unrelated fixture identity was not captured: {error}");
        }
    };
    let unrelated = TokenChild {
        pid: ProcessId::new(i32::try_from(unrelated_process.id()).expect("a positive pid")).expect("a positive pid"),
        token: unrelated_token,
        child: Some(unrelated_process),
    };
    let mut command = trogonai_harness_host::Command::new("sh")
        .arg("-c")
        .arg(
            "while [ ! -s \"$1\" ]; do sleep 0.01; done; \
             \"$3\" --exact terminal_session::tests::detached_terminal_descendant --nocapture & \
             printf 'DETACHED_ROOT_HOLDING\\n'; wait",
        )
        .arg("leader")
        .arg(release.to_string_lossy())
        .arg(heartbeat.to_string_lossy())
        .arg(
            std::env::current_exe()
                .expect("the fixture can re-execute itself")
                .to_string_lossy(),
        );
    command.env.insert(
        "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_READY".to_owned(),
        ready.to_string_lossy().into_owned(),
    );
    command.env.insert(
        "TROGONAI_AGENT_TEST_DETACHED_TERMINAL_HEARTBEAT".to_owned(),
        heartbeat.to_string_lossy().into_owned(),
    );
    let launch = TerminalLaunch::bare(command, TerminalSize::new(24, 80));
    let mut handle =
        ClosingTerminal(block_on(NativeTerminalSessions::new().open(launch)).expect("the terminal shell starts"));
    let mut events = handle.0.events().expect("one event subscriber");
    let mut root = None;
    let announced = Instant::now() + Duration::from_secs(2);
    loop {
        match events.next().now_or_never() {
            Some(Some(Ok(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(pid))))) => {
                root = Some(pid);
            }
            Some(Some(Ok(TerminalEvent::Output(_)))) => {}
            Some(Some(Ok(TerminalEvent::Ended(_)))) | Some(None) => {
                panic!("root ended before the adoption gate was held");
            }
            Some(Some(Err(error))) => panic!("public root readiness failed: {error}"),
            _ => {}
        }
        if root.is_some() && owner_gate.gate.entered_at.get().is_some() {
            break;
        }
        assert!(
            Instant::now() < announced,
            "supervisor must acknowledge the child lock before the detached child is born"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !owner_gate.gate.timed_out.load(Ordering::SeqCst),
        "owner-gate timeout is a setup failure, not cleanup failure"
    );
    drop(events);
    let root = root.expect("CommandStarted named the root");
    std::fs::write(&release, b"go\n").expect("the root may fork");
    let born = Instant::now();
    wait_until(
        || {
            std::fs::read_to_string(&ready)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
                .and_then(ProcessId::new)
                .is_some()
                && std::fs::metadata(&heartbeat).is_ok_and(|file| file.len() > 0)
                && std::fs::metadata(&unrelated_heartbeat).is_ok_and(|file| file.len() > 0)
        },
        "the detached child and the unrelated process must heartbeat while the root is alive",
    );
    let child_pid = ProcessId::new(
        std::fs::read_to_string(&ready)
            .expect("descendant pid file")
            .trim()
            .parse()
            .expect("descendant pid integer"),
    )
    .expect("descendant pid");
    let child_token = processes
        .capture_token(&child_pid.get().to_string())
        .expect("the detached child has a real instance token while the root is alive");
    let owned = TokenChild {
        pid: child_pid,
        token: child_token.clone(),
        child: None,
    };
    let root_token = processes
        .capture_token(&root.get().to_string())
        .expect("root token while the root is alive");
    assert_eq!(
        processes.match_token(&root.get().to_string(), &root_token),
        TokenMatch::Matched,
        "the root instance must still match before close"
    );
    assert_eq!(
        processes.match_token(&child_pid.get().to_string(), &child_token),
        TokenMatch::Matched,
        "the detached child's captured token must match that same live instance"
    );
    let table =
        crate::process_lineage::NativeProcessLineage::snapshot().expect("lineage is readable while the root is alive");
    let root_row = table.iter().find(|entry| entry.pid == root).expect("the live root row");
    let child_row = table
        .iter()
        .find(|entry| entry.pid == child_pid)
        .expect("the live detached child row");
    assert_eq!(
        child_row.parent,
        Some(root),
        "the detached child must still name the live root as its parent"
    );
    assert_eq!(
        child_row.parent_identity,
        Some(root_row.identity),
        "parent identity must match the live root row"
    );
    let root_native = rustix::process::Pid::from_raw(root.get()).expect("root pid");
    let child_native = rustix::process::Pid::from_raw(child_pid.get()).expect("child pid");
    let root_group = rustix::process::getpgid(Some(root_native)).expect("root group");
    let child_group = rustix::process::getpgid(Some(child_native)).expect("child group");
    assert_ne!(
        root_group, child_group,
        "the child must already be in a different process group"
    );
    assert!(
        rustix::process::test_kill_process(root_native).is_ok(),
        "the root must still be alive at identity capture"
    );
    assert!(
        born.elapsed() < Duration::from_secs(4),
        "fixture self-expiry cannot be reached before close"
    );
    let unrelated_before = std::fs::metadata(&unrelated_heartbeat)
        .expect("unrelated heartbeat")
        .len();
    let discovery = arm(child_pid);
    let mut closing = handle.0.close(Duration::ZERO);
    assert!(
        closing
            .as_mut()
            .poll(&mut std::task::Context::from_waker(futures_util::task::noop_waker_ref()))
            .is_pending(),
        "public zero-grace close must be waiting on the held child mutex"
    );
    wait_until(
        || owner_gate.gate.close_waiting_at.get().is_some(),
        "close worker must block on the supervisor's child mutex before adoption is released",
    );
    assert!(
        !owner_gate.gate.timed_out.load(Ordering::SeqCst),
        "owner-gate timeout is a setup failure, not cleanup failure"
    );
    drop(release_gate);
    block_on(closing);
    assert!(
        owner_gate.gate.received_release.load(Ordering::SeqCst),
        "the supervisor gate must have been released on purpose"
    );
    assert!(
        !owner_gate.gate.timed_out.load(Ordering::SeqCst),
        "owner-gate timeout is a setup failure, not cleanup failure"
    );
    let entry_known = discovery
        .entry_known
        .lock()
        .expect("discovery poisoned")
        .clone()
        .expect("close entry must record tracked descendants before group kill");
    let before_refresh = discovery
        .before_refresh_known
        .lock()
        .expect("discovery poisoned")
        .clone()
        .expect("close kill refresh must record descendants known before that refresh");
    assert!(
        !entry_known.contains(&child_pid) && !before_refresh.contains(&child_pid),
        "setup failed: the detached child was adopted before close's own refresh"
    );
    assert!(
        discovery.refreshes.load(Ordering::SeqCst) >= 1,
        "close must reach a real descendant refresh"
    );
    let discovered_before_group_kill = discovery.discovered_before_group_kill.load(Ordering::SeqCst);
    let foreign_parent = *discovery.foreign_parent.lock().expect("discovery poisoned");
    if !discovered_before_group_kill {
        assert!(
            !discovery.vanished_before_foreign_parent.load(Ordering::SeqCst),
            "setup failed: the untracked child vanished before a foreign parent was observed"
        );
        assert!(
            !discovery.reparent_timed_out.load(Ordering::SeqCst),
            "setup failed: the live root was still the parent when close refreshed"
        );
        assert!(
            foreign_parent.is_some(),
            "close must observe a foreign parent before its first late discovery"
        );
    }
    assert!(
        born.elapsed() < Duration::from_secs(4),
        "fixture self-expiry cannot count as cleanup"
    );
    let child_after = processes.match_token(&child_pid.get().to_string(), &child_token);
    let root_after = processes.match_token(&root.get().to_string(), &root_token);
    println!(
        "{}",
        serde_json::json!({
            "scenario": "public-zero-grace-detached-child-first-close-discovery",
            "root_pid": root.get(),
            "root_instance": root_token.as_str(),
            "child_pid": child_pid.get(),
            "child_instance": child_token.as_str(),
            "child_parent_while_root_alive": child_row.parent.map(ProcessId::get),
            "foreign_parent_before_refresh": foreign_parent.flatten().map(ProcessId::get),
            "discovered_before_root_group_kill": discovered_before_group_kill,
            "root_pgid": root_group.as_raw_nonzero().get(),
            "child_pgid": child_group.as_raw_nonzero().get(),
            "known_at_close_entry": entry_known.iter().copied().map(ProcessId::get).collect::<Vec<_>>(),
            "known_before_close_refresh": before_refresh.iter().copied().map(ProcessId::get).collect::<Vec<_>>(),
            "child_after": format!("{child_after:?}"),
            "root_after": format!("{root_after:?}"),
            "requested_grace_ms": 0
        })
    );
    // A token still matches a zombie, so a killed orphan its reaper has not
    // collected yet reads as `Matched`; it has ended all the same.
    assert!(
        matches!(child_after, TokenMatch::Missing | TokenMatch::Mismatched)
            || ended_or_awaiting_another_reaper(child_pid),
        "the original detached instance must be gone or mismatched after public zero-grace close"
    );
    assert!(
        matches!(root_after, TokenMatch::Missing | TokenMatch::Mismatched) || ended_or_awaiting_another_reaper(root),
        "the original root instance must be gone or mismatched after public zero-grace close"
    );
    assert_eq!(
        processes.match_token(&unrelated.pid.get().to_string(), &unrelated.token),
        TokenMatch::Matched,
        "cleanup must preserve the unrelated process identity"
    );
    wait_until(
        || std::fs::metadata(&unrelated_heartbeat).is_ok_and(|stat| stat.len() > unrelated_before),
        "cleanup must preserve actual unrelated heartbeat progress",
    );
    let selector_after = root_probe.child().lock().expect("child mutex").descendants.root;
    assert_eq!(
        selector_after, None,
        "public zero-grace close must still clear the root discovery selector"
    );
    drop(owned);
    drop(unrelated);
}
