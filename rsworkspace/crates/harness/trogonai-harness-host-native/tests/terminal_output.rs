//! Output at the native terminal command boundary.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

use std::collections::BTreeMap;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use futures_executor::block_on;
use futures_util::{FutureExt as _, StreamExt as _};
use trogonai_harness_host::Command;
use trogonai_harness_host::process::ExitStatus;
use trogonai_harness_host::terminal_session::{
    TerminalEvent, TerminalEvents, TerminalHandle, TerminalLaunch, TerminalSessions, TerminalSize,
};
use trogonai_harness_host_native::terminal_session::NativeTerminalSessions;

struct OpenTerminal(Box<dyn TerminalHandle>);

impl Drop for OpenTerminal {
    fn drop(&mut self) {
        block_on(self.0.close(Duration::from_millis(100)));
    }
}

/// Starts `script` under `/bin/sh` in a terminal of its own.
fn open_script(script: &str) -> (OpenTerminal, TerminalEvents) {
    let launch = TerminalLaunch::bare(
        Command::new("/bin/sh").arg("-c").arg(script).with_only(BTreeMap::new()),
        TerminalSize::new(24, 80),
    );
    let mut handle =
        OpenTerminal(block_on(NativeTerminalSessions::new().open(launch)).expect("the terminal command starts"));
    let events = handle.0.events().expect("the terminal has one event stream");
    (handle, events)
}

fn collect_command(command: &str, input_after_ready: bool) -> Vec<TerminalEvent> {
    let (handle, mut events) = open_script(command);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut collected = Vec::new();
    let mut output = Vec::new();
    let mut input_sent = !input_after_ready;
    loop {
        match events.next().now_or_never() {
            Some(Some(Ok(event))) => {
                if let TerminalEvent::Output(bytes) = &event {
                    output.extend_from_slice(bytes);
                    if !input_sent && output.windows(5).any(|part| part == b"READY") {
                        block_on(handle.0.write(b"go\n")).expect("the ready command accepts input");
                        input_sent = true;
                    }
                }
                collected.push(event);
            }
            Some(Some(Err(error))) => panic!("terminal event failed: {error}; {collected:?}"),
            Some(None) => break,
            None => {
                assert!(Instant::now() < deadline, "the terminal did not finish: {collected:?}");
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
    assert!(input_sent, "the command never became ready: {collected:?}");
    assert!(
        matches!(collected.last(), Some(TerminalEvent::Ended(ExitStatus::Code(0)))),
        "successful completion follows every output event: {collected:?}"
    );
    collected
}

fn assert_final_output(events: &[TerminalEvent], iteration: usize) {
    let output: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            TerminalEvent::Output(bytes) => Some(bytes.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    let marker = b"FINAL_OUTPUT_SENTINEL";
    assert_eq!(
        output.windows(marker.len()).filter(|part| *part == marker).count(),
        1,
        "iteration {iteration} lost or duplicated output: {events:?}"
    );
}

#[test]
fn short_terminal_commands_keep_their_final_output() {
    for batch in 0..8 {
        thread::scope(|scope| {
            let journeys: Vec<_> = (0..8)
                .map(|offset| {
                    scope.spawn(move || {
                        let iteration = batch * 8 + offset;
                        let events = collect_command("printf FINAL_OUTPUT_SENTINEL", false);
                        assert_final_output(&events, iteration);
                    })
                })
                .collect();
            for journey in journeys {
                journey.join().expect("the terminal journey completes");
            }
        });
    }
}

#[test]
fn a_ready_terminal_keeps_output_written_immediately_before_exit() {
    for batch in 0..4 {
        thread::scope(|scope| {
            let journeys: Vec<_> = (0..8)
                .map(|offset| {
                    scope.spawn(move || {
                        let iteration = batch * 8 + offset;
                        let events =
                            collect_command("printf READY; IFS= read -r value; printf FINAL_OUTPUT_SENTINEL", true);
                        assert_final_output(&events, iteration);
                    })
                })
                .collect();
            for journey in journeys {
                journey.join().expect("the terminal journey completes");
            }
        });
    }
}

/// Starts `script` like [`open_script`] and forwards every event it reports,
/// so a test can wait on them with a deadline instead of spinning.
fn start_script(script: &str) -> (OpenTerminal, mpsc::Receiver<TerminalEvent>) {
    let (handle, mut events) = open_script(script);
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        block_on(async {
            while let Some(Ok(event)) = events.next().await {
                if sender.send(event).is_err() {
                    break;
                }
            }
        });
    });
    (handle, receiver)
}

/// What [`read_until`] stopped on.
#[derive(Debug, PartialEq, Eq)]
enum Reached {
    /// The output so far contains the marker.
    Marker,
    /// The command ended this way.
    Ended(ExitStatus),
    /// The deadline passed first.
    Deadline,
}

/// Appends output to `output` until it contains `marker` (when one is
/// given), the command ends, or `deadline` passes.
fn read_until(
    events: &mpsc::Receiver<TerminalEvent>,
    output: &mut Vec<u8>,
    marker: Option<&[u8]>,
    deadline: Instant,
) -> Reached {
    loop {
        let Ok(event) = events.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
            return Reached::Deadline;
        };
        match event {
            TerminalEvent::Output(bytes) => {
                output.extend_from_slice(&bytes);
                if marker.is_some_and(|marker| output.windows(marker.len()).any(|part| part == marker)) {
                    return Reached::Marker;
                }
            }
            TerminalEvent::Ended(status) => return Reached::Ended(status),
            TerminalEvent::Lifecycle(_) => {}
        }
    }
}

#[test]
fn a_terminal_command_can_open_its_controlling_terminal() {
    let (_handle, events) = start_script(
        "if exec 3<>/dev/tty; then printf CONTROLLING_TERMINAL_OPENED; else printf CONTROLLING_TERMINAL_MISSING; fi",
    );
    let mut output = Vec::new();
    let ended = read_until(&events, &mut output, None, Instant::now() + Duration::from_secs(10));
    let text = String::from_utf8_lossy(&output);
    assert!(
        text.contains("CONTROLLING_TERMINAL_OPENED"),
        "/dev/tty is the command's pty: {text:?}"
    );
    assert_eq!(ended, Reached::Ended(ExitStatus::Code(0)), "output: {text:?}");
}

#[test]
fn ctrl_c_written_to_the_terminal_interrupts_the_foreground_command() {
    let (handle, events) =
        start_script("trap 'printf INTERRUPTED; exit 7' INT; printf READY; /bin/sleep 30; printf NOT_INTERRUPTED");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut output = Vec::new();
    assert_eq!(
        read_until(&events, &mut output, Some(b"READY"), deadline),
        Reached::Marker,
        "the command became ready: {:?}",
        String::from_utf8_lossy(&output)
    );
    // `^C` is only a byte here: the line discipline turns it into SIGINT for
    // the foreground process group, so no signal comes from this process.
    block_on(handle.0.write(b"\x03")).expect("the running command accepts input");
    let ended = read_until(&events, &mut output, None, deadline);
    let text = String::from_utf8_lossy(&output);
    assert!(text.contains("INTERRUPTED"), "the shell's INT trap ran: {text:?}");
    assert!(!text.contains("NOT_INTERRUPTED"), "sleep was interrupted too: {text:?}");
    assert_eq!(ended, Reached::Ended(ExitStatus::Code(7)), "output: {text:?}");
}
