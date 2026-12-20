//! Closing a session must not let a script reach its next command.
//!
//! Every script here waits for a `sleep` and then writes a marker. After each
//! descendant signal the probe holds the close until the waiting shell has
//! exited, so a shell that was not signalled before its `sleep` always has
//! time to write the marker.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use futures_executor::block_on;
use trogonai_harness_host::ExitStatus;
use trogonai_harness_host::process_lineage::ProcessId;
use trogonai_harness_host::terminal_session::{TerminalLaunch, TerminalSessions as _, TerminalSize};

use super::{ClosingTerminal, NativeTerminalSessions, RootSelectorProbe};

const HANG_GUARD: Duration = Duration::from_secs(30);

const WAITING_SCRIPT: &str =
    "sleep 300 & child=$!; printf '%s\\n' \"$$\" > \"$1\"; wait \"$child\"; printf continued > \"$2\"";

thread_local! {
    static HOLD: RefCell<Option<Hold>> = const { RefCell::new(None) };
}

struct Hold {
    shell: ProcessId,
    signals: usize,
}

pub(in crate::terminal_session) fn after_descendant_signal() {
    HOLD.with(|slot| {
        if let Some(hold) = slot.borrow_mut().as_mut() {
            hold.signals += 1;
            wait_until(
                || crate::process_lineage::has_exited(hold.shell),
                "the waiting shell must exit, signalled or not",
            );
        }
    });
}

fn wait_until(mut ready: impl FnMut() -> bool, message: &str) {
    let deadline = Instant::now() + HANG_GUARD;
    while !ready() {
        assert!(Instant::now() < deadline, "{message}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Closes a session running `script` once its shell waits, and returns how the
/// root ended. `script` gets [`WAITING_SCRIPT`], the ready path and the marker
/// path as its arguments.
fn close_waiting_script(label: &str, script: &str, grace: Duration) -> ExitStatus {
    let scratch = crate::scratch::TempTree::new(label);
    let ready = scratch.path("ready");
    let marker = scratch.path("after-cancel");
    let probe = RootSelectorProbe::new();
    let command = trogonai_harness_host::Command::new("sh")
        .arg("-c")
        .arg(script)
        .arg(WAITING_SCRIPT)
        .arg(ready.to_string_lossy())
        .arg(marker.to_string_lossy());
    let launch = TerminalLaunch::bare(command, TerminalSize::new(24, 80));
    let mut handle = ClosingTerminal(block_on(NativeTerminalSessions::new().open(launch)).expect("sh can start"));
    let _events = handle.0.events();
    let mut shell = None;
    wait_until(
        || {
            shell = std::fs::read_to_string(&ready)
                .ok()
                .and_then(|text| text.strip_suffix('\n')?.parse().ok())
                .and_then(ProcessId::new);
            shell.is_some()
        },
        "the shell must start its sleep",
    );
    let shell = shell.expect("the shell announced its pid");

    HOLD.with(|slot| *slot.borrow_mut() = Some(Hold { shell, signals: 0 }));
    let child = probe.child();
    let status = {
        let mut child = child.lock().expect("the session state is not poisoned");
        child.close(Instant::now() + grace);
        child.status.expect("close reaps the root")
    };
    let hold = HOLD.with(|slot| slot.borrow_mut().take()).expect("the hold is armed");

    assert!(hold.signals > 0, "close must have signalled a descendant");
    assert!(!marker.exists(), "the cancelled script must not run its next command");
    status
}

#[test]
fn a_shell_asked_to_end_does_not_run_its_next_command() {
    let status = close_waiting_script("cancel-asked", "eval \"$0\"", HANG_GUARD);
    assert_eq!(status, ExitStatus::Signal(rustix::process::Signal::TERM.as_raw()));
}

#[test]
fn a_shell_killed_without_grace_does_not_run_its_next_command() {
    let status = close_waiting_script("cancel-told", "eval \"$0\"", Duration::ZERO);
    assert_eq!(status, ExitStatus::Signal(rustix::process::Signal::KILL.as_raw()));
}

/// `set -m` gives the inner shell a process group the root's signal misses.
#[test]
fn a_shell_in_its_own_group_does_not_run_its_next_command() {
    close_waiting_script(
        "cancel-own-group",
        "set -m; sh -c \"$0\" sh \"$1\" \"$2\" & wait",
        Duration::ZERO,
    );
}
