//! Tests for the wasm terminal surface.

use super::*;
use crate::interactive_entry::{InteractiveRunError, Shutdown};
use std::cell::RefCell;

#[derive(Default)]
struct RecordingApp {
    events: RefCell<Vec<&'static str>>,
}

impl InteractiveApplication for RecordingApp {
    type Error = String;

    fn run(&mut self) -> Result<(), InteractiveRunError<Self::Error>> {
        self.events.borrow_mut().push("run");
        Ok(())
    }

    fn release_terminal(&mut self) {}

    fn shutdown(&mut self) -> Shutdown {
        self.events.borrow_mut().push("shutdown");
        Shutdown::default()
    }
}

#[test]
fn process_init_arguments_drive_the_cooperative_interactive_path() {
    let deps = cooperative_deps::<RecordingApp>();
    let observed = RefCell::new(None);
    run_from_args(&[], &deps, |launch| {
        *observed.borrow_mut() = Some(applied_launch(launch));
        Ok(RecordingApp::default())
    })
    .expect("interactive launch runs");
    assert!(observed.borrow().is_some());
}

#[test]
fn noninteractive_arguments_are_rejected() {
    let deps = cooperative_deps::<RecordingApp>();
    let error = run_from_args(&["ask".to_owned(), "hi".to_owned()], &deps, |_| {
        Ok(RecordingApp::default())
    })
    .expect_err("non-interactive args are refused");
    assert_eq!(error, WasmTerminalError::InteractiveLaunchRequired);
}

#[test]
fn malformed_arguments_are_not_reported_as_noninteractive() {
    let deps = cooperative_deps::<RecordingApp>();
    let error = run_from_args(
        &["--resume".to_owned(), "one".to_owned(), "two".to_owned()],
        &deps,
        |_| Ok(RecordingApp::default()),
    )
    .expect_err("multiple resume targets are malformed");
    assert_eq!(error, WasmTerminalError::InvalidArguments);
}

#[test]
fn nonzero_cooperative_exit_is_reported_as_terminal_failure() {
    let deps = cooperative_deps::<RecordingApp>();
    let error = run_from_args(&[], &deps, |_| {
        Err(InteractiveInitError::Config("invalid launch".to_owned()))
    })
    .expect_err("a handled nonzero exit is still a wasm entry failure");
    assert_eq!(error, WasmTerminalError::Exited(1));
}
