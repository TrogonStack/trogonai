use trogonai_harness_host::background_process::BackgroundProcessError;

use super::*;

#[derive(Default)]
struct FakeProcesses {
    capture: Option<Result<ProcessInstanceToken, BackgroundProcessError>>,
}

impl BackgroundProcesses for FakeProcesses {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.capture.clone().expect("a configured capture result")
    }
}

fn token(text: &str) -> ProcessInstanceToken {
    text.parse().expect("a well formed token")
}

fn target(pid: i32, text: &str) -> SignalTarget {
    SignalTarget {
        pid: ProcessId::new(pid).expect("a valid process id"),
        token: token(text),
    }
}

const RUN_A: &str = "linux:0123456789abcdef0123456789abcdef:7";
const RUN_B: &str = "linux:0123456789abcdef0123456789abcdef:9";

#[test]
fn the_same_run_matches() {
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    assert!(matches_signal_target(&processes, &target(100, RUN_A)));
}

#[test]
fn a_different_run_under_the_same_pid_does_not_match() {
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_B))),
    };
    assert!(!matches_signal_target(&processes, &target(100, RUN_A)));
}

#[test]
fn a_pid_with_nothing_running_under_it_does_not_match() {
    let processes = FakeProcesses {
        capture: Some(Err(BackgroundProcessError::ProcessNotFound)),
    };
    assert!(!matches_signal_target(&processes, &target(100, RUN_A)));
}

#[test]
fn a_host_that_cannot_say_does_not_match() {
    let processes = FakeProcesses {
        capture: Some(Err(BackgroundProcessError::Unsupported)),
    };
    assert!(!matches_signal_target(&processes, &target(100, RUN_A)));
}

#[test]
fn force_close_fallback_does_not_erase_an_incomplete_tree_operation() {
    assert!(!force_close_signal_incomplete(Some(true)));
    assert!(force_close_signal_incomplete(Some(false)));
    assert!(force_close_signal_incomplete(None));
}

#[test]
fn a_terminal_signal_completes_only_once_both_halves_land() {
    let complete = DeliverySummary {
        delivered: 3,
        incomplete: false,
    };
    let incomplete = DeliverySummary {
        delivered: 2,
        incomplete: true,
    };
    assert!(terminal_signal_completed(complete, ProcessGroupDelivery::Delivered));
    assert!(terminal_signal_completed(complete, ProcessGroupDelivery::Missing));
    assert!(!terminal_signal_completed(complete, ProcessGroupDelivery::Failed));
    assert!(!terminal_signal_completed(incomplete, ProcessGroupDelivery::Delivered));
    assert!(!terminal_signal_completed(incomplete, ProcessGroupDelivery::Missing));
    assert!(!terminal_signal_completed(incomplete, ProcessGroupDelivery::Failed));
}
