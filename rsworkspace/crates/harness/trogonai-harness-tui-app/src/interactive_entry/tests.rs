//! Tests for the interactive entry point.

use std::cell::RefCell;
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;

use trogonai_harness_interaction::app_session_runtime::ResumeHandoffState;
use trogonai_harness_types::SessionId;

#[cfg(unix)]
use signal_hook::consts::signal::SIGINT;
#[cfg(unix)]
use signal_hook::flag;
#[cfg(unix)]
use signal_hook::low_level;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Failure(&'static str);

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

struct App {
    events: Rc<RefCell<Vec<&'static str>>>,
    notification_error: Option<Failure>,
    run_error: Option<InteractiveRunError<Failure>>,
    shutdown: Option<Shutdown>,
    shutdown_failure: Option<String>,
    raise_sigint_during_shutdown: bool,
    terminal_released: bool,
}

impl InteractiveApplication for App {
    type Error = Failure;

    fn start_mcp_discovery(&mut self) {
        self.events.borrow_mut().push("mcp-discovery");
    }

    fn rebind_after_init(&mut self) {
        self.events.borrow_mut().push("rebind-after-init");
    }

    fn start_resumed_session_warmup(&mut self) {
        self.events.borrow_mut().push("resume-reconciliation");
    }

    fn configure_notifications(&mut self) -> Result<(), Self::Error> {
        self.events.borrow_mut().push("notifications");
        self.notification_error.take().map_or(Ok(()), Err)
    }

    fn play_startup_sound(&mut self) {
        self.events.borrow_mut().push("startup-sound");
    }

    fn start_auto_upgrade(&mut self) {
        self.events.borrow_mut().push("auto-upgrade");
    }

    fn start_file_index(&mut self) {
        self.events.borrow_mut().push("file-index");
    }

    fn start_model_cache_warmup(&mut self) {
        self.events.borrow_mut().push("model-cache");
    }

    fn run(&mut self) -> Result<(), InteractiveRunError<Self::Error>> {
        self.events.borrow_mut().push("run");
        self.run_error.take().map_or(Ok(()), Err)
    }

    fn release_terminal(&mut self) {
        if !self.terminal_released {
            self.terminal_released = true;
            self.events.borrow_mut().push("terminal-release");
        }
    }

    fn take_upgrade_relaunch_request(&mut self) -> Option<RelaunchRequest> {
        self.shutdown.as_ref()?.relaunch.clone()
    }

    fn shutdown(&mut self) -> Shutdown {
        self.release_terminal();
        self.events.borrow_mut().push("shutdown");
        #[cfg(unix)]
        if self.raise_sigint_during_shutdown {
            let _ = signal_hook::low_level::raise(signal_hook::consts::signal::SIGINT);
        }
        let mut shutdown = self.shutdown.take().unwrap_or_default();
        if shutdown.failure.is_none() {
            shutdown.failure = self.shutdown_failure.take();
        }
        shutdown
    }

    fn format_resume_handoff(session_id: &str, terminal_columns: u16) -> Option<String> {
        let single_row = format!("Continue session with: trogonai-agent --resume {session_id}\n");
        if single_row.trim_end().len() <= usize::from(terminal_columns) {
            Some(single_row)
        } else {
            Some(format!(
                "Continue session with:\n  trogonai-agent --resume {session_id}\n"
            ))
        }
    }
}

fn launch() -> InteractiveLaunch {
    InteractiveLaunch::default()
}

fn handoff(id: &str) -> ResumeHandoff {
    let session_id = SessionId::new(id).expect("a session id");
    ResumeHandoff::from_state(ResumeHandoffState::Ready { session_id }).expect("a ready handoff")
}

type Captured = (
    Rc<RefCell<Vec<String>>>,
    Rc<RefCell<Vec<String>>>,
    Rc<RefCell<Vec<Vec<String>>>>,
);

fn deps(events: &Rc<RefCell<Vec<&'static str>>>, captured: &Captured) -> InteractiveDeps<App> {
    let worker_events = events.clone();
    let stderr = captured.0.clone();
    let stdout = captured.1.clone();
    let replacements = captured.2.clone();
    InteractiveDeps {
        start_worker: Rc::new(move |_| {
            worker_events.borrow_mut().push("worker-thread");
            Ok(())
        }),
        write_stderr: Rc::new(move |text| {
            stderr.borrow_mut().push(text.to_owned());
            Ok(())
        }),
        write_stdout: Rc::new(move |text| {
            stdout.borrow_mut().push(text.to_owned());
            Ok(())
        }),
        format_unexpected_error: Rc::new(|error| Some(format!("trogonai-agent: {error}\n"))),
        replace_process: Rc::new(move |_, args| {
            replacements.borrow_mut().push(args.to_vec());
            Err("InvalidExe".to_owned())
        }),
    }
}

fn app(events: Rc<RefCell<Vec<&'static str>>>) -> App {
    App {
        events,
        notification_error: None,
        run_error: None,
        shutdown: None,
        shutdown_failure: None,
        raise_sigint_during_shutdown: false,
        terminal_released: false,
    }
}

fn app_with_shutdown(events: Rc<RefCell<Vec<&'static str>>>, shutdown: Shutdown) -> App {
    App {
        events,
        notification_error: None,
        run_error: None,
        shutdown: Some(shutdown),
        shutdown_failure: None,
        raise_sigint_during_shutdown: false,
        terminal_released: false,
    }
}

#[test]
fn complete_entry_skips_app_initialization_for_handled_cli_outcomes() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);

    let returned = run::<App, _>(BeforeInteractiveResult::Returned, &deps, |_| {
        panic!("a handled command must not initialize the app")
    })
    .expect("a handled success returns");
    let exited = run::<App, _>(BeforeInteractiveResult::Exit(42), &deps, |_| {
        panic!("a handled command must not initialize the app")
    })
    .expect("a handled exit returns");

    assert_eq!(returned, 0);
    assert_eq!(exited, 42);
    assert!(events.borrow().is_empty());
}

#[test]
fn complete_entry_moves_the_interactive_launch_into_the_lifecycle() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);

    let code = run(BeforeInteractiveResult::Interactive(launch()), &deps, |_| {
        Ok(app(events.clone()))
    })
    .expect("the interactive app runs");

    assert_eq!(code, 0);
    assert!(events.borrow().contains(&"run"));
}

#[cfg(unix)]
#[test]
fn native_process_replacement_reports_launch_failure() {
    let error = replace_process_default(
        Path::new("/trogonai-executable-that-does-not-exist"),
        &["trogonai".to_owned(), "resume".to_owned()],
    )
    .expect_err("a missing executable cannot replace this process");

    assert!(!error.is_empty());
}

#[test]
fn active_startup_and_shutdown_preserve_lifecycle_order() {
    let events = Rc::new(RefCell::new(vec!["init"]));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);

    let outcome =
        run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(app(events.clone()))).expect("the app runs");

    assert_eq!(outcome, RunOutcome::Returned);
    assert_eq!(
        events.borrow().as_slice(),
        [
            "init",
            "mcp-discovery",
            "rebind-after-init",
            "notifications",
            "startup-sound",
            "auto-upgrade",
            "file-index",
            "worker-thread",
            "model-cache",
            "run",
            "terminal-release",
            "shutdown",
        ]
    );
}

#[test]
fn resumed_sessions_reconcile_before_notifications_and_worker_start() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);

    run_interactive_with_deps(&mut launch(), true, &deps, |_| Ok(app(events.clone()))).expect("the resumed app runs");

    let events = events.borrow();
    let reconciliation = events
        .iter()
        .position(|event| *event == "resume-reconciliation")
        .expect("reconciliation ran");
    let notifications = events
        .iter()
        .position(|event| *event == "notifications")
        .expect("notifications ran");
    let worker = events
        .iter()
        .position(|event| *event == "worker-thread")
        .expect("worker ran");
    assert!(reconciliation < notifications && notifications < worker);
}

#[test]
fn cooperative_execution_skips_native_services_workers_and_handoffs() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);
    let mut cooperative = app(events.clone());
    cooperative.shutdown = Some(Shutdown {
        relaunch: Some(RelaunchRequest::new("/tmp/trogonai-upgraded")),
        handoff: Some(handoff("rust-session-123")),
        ..Shutdown::default()
    });

    let outcome = run_interactive_cooperative_with_deps(&mut launch(), &deps, |_| Ok(cooperative))
        .expect("the cooperative app runs");

    assert_eq!(outcome, RunOutcome::Returned);
    assert_eq!(events.borrow().as_slice(), ["run", "terminal-release", "shutdown"]);
    assert!(captured.0.borrow().is_empty());
    assert!(captured.1.borrow().is_empty());
    assert!(captured.2.borrow().is_empty());
}

#[test]
fn notification_configuration_failure_cleans_up_without_entry_reporting() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);
    let mut failing = app(events.clone());
    failing.notification_error = Some(Failure("NotificationFailed"));

    let error =
        run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(failing)).expect_err("notification setup fails");

    assert_eq!(error, Failure("NotificationFailed"));
    assert!(captured.0.borrow().is_empty());
    assert_eq!(
        events.borrow().as_slice(),
        [
            "mcp-discovery",
            "rebind-after-init",
            "notifications",
            "terminal-release",
            "shutdown",
        ]
    );
}

#[test]
fn run_failures_release_terminal_before_reporting_and_shutdown() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);
    let mut failing = app(events.clone());
    failing.run_error = Some(InteractiveRunError::Unexpected(Failure("RunFailed")));

    let error = run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(failing)).expect_err("the run fails");

    assert_eq!(error, Failure("RunFailed"));
    assert_eq!(captured.0.borrow().as_slice(), ["trogonai-agent: RunFailed\n"]);
    let events = events.borrow();
    let release = events
        .iter()
        .position(|event| *event == "terminal-release")
        .expect("terminal released");
    let shutdown = events
        .iter()
        .position(|event| *event == "shutdown")
        .expect("shutdown ran");
    assert!(release < shutdown);
}

#[test]
fn worker_start_failures_release_terminal_before_reporting_and_shutdown() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let mut deps = deps(&events, &captured);
    let worker_events = events.clone();
    deps.start_worker = Rc::new(move |_| {
        worker_events.borrow_mut().push("worker-thread");
        Err(Failure("WorkerStartFailed"))
    });

    let error = run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(app(events.clone())))
        .expect_err("worker startup fails");

    assert_eq!(error, Failure("WorkerStartFailed"));
    assert_eq!(captured.0.borrow().as_slice(), ["trogonai-agent: WorkerStartFailed\n"]);
    assert_eq!(
        events.borrow().as_slice(),
        [
            "mcp-discovery",
            "rebind-after-init",
            "notifications",
            "startup-sound",
            "auto-upgrade",
            "file-index",
            "worker-thread",
            "terminal-release",
            "shutdown",
        ]
    );
}

#[test]
fn run_error_identity_survives_formatter_and_writer_failures() {
    for formatter_fails in [true, false] {
        let events = Rc::new(RefCell::new(Vec::new()));
        let captured: Captured = Default::default();
        let mut deps = deps(&events, &captured);
        if formatter_fails {
            deps.format_unexpected_error = Rc::new(|_| None);
        } else {
            deps.write_stderr = Rc::new(|_| Err("closed".to_owned()));
        }
        let mut failing = app(events);
        failing.run_error = Some(InteractiveRunError::Unexpected(Failure("RunFailed")));

        let error = run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(failing))
            .expect_err("the run error is preserved");

        assert_eq!(error, Failure("RunFailed"));
    }
}

#[test]
fn unexpected_init_errors_are_reported_once_and_preserve_identity() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);

    let error = run_interactive_with_deps::<App, _>(&mut launch(), false, &deps, |_| {
        Err(InteractiveInitError::Unexpected(Failure("InitFailed")))
    })
    .expect_err("initialization fails");

    assert_eq!(error, Failure("InitFailed"));
    assert_eq!(captured.0.borrow().as_slice(), ["trogonai-agent: InitFailed\n"]);
    assert!(events.borrow().is_empty());
}

#[test]
fn terminal_input_closure_cleans_up_without_reporting_or_handoff() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);
    let mut closed = app(events);
    closed.run_error = Some(InteractiveRunError::TerminalInputClosed);
    closed.shutdown = Some(Shutdown {
        handoff: Some(handoff("rust-session-123")),
        ..Shutdown::default()
    });

    let outcome =
        run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(closed)).expect("input closure is cleanup");

    assert_eq!(outcome, RunOutcome::Returned);
    assert!(captured.0.borrow().is_empty());
    assert!(captured.1.borrow().is_empty());
}

#[test]
fn orderly_shutdown_prints_the_validated_resume_handoff() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);
    let mut finishing = app(events);
    finishing.shutdown = Some(Shutdown {
        handoff: Some(handoff("rust-session-123")),
        resume_handoff_columns: 80,
        ..Shutdown::default()
    });

    let outcome =
        run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(finishing)).expect("the app shuts down");

    assert_eq!(outcome, RunOutcome::Returned);
    assert_eq!(
        captured.1.borrow().as_slice(),
        ["Continue session with: trogonai-agent --resume rust-session-123\n"]
    );
}

#[test]
fn orderly_shutdown_formats_the_handoff_for_the_captured_terminal_width() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);
    let mut finishing = app(events);
    finishing.shutdown = Some(Shutdown {
        handoff: Some(handoff("rust-session-123")),
        resume_handoff_columns: 20,
        ..Shutdown::default()
    });

    run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(finishing)).expect("the app shuts down");

    assert_eq!(
        captured.1.borrow().as_slice(),
        ["Continue session with:\n  trogonai-agent --resume rust-session-123\n"]
    );
}

#[test]
fn resume_handoff_writer_failures_are_ignored() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let mut deps = deps(&events, &captured);
    deps.write_stdout = Rc::new(|_| Err("closed".to_owned()));
    let mut finishing = app(events);
    finishing.shutdown = Some(Shutdown {
        handoff: Some(handoff("rust-session-123")),
        resume_handoff_columns: 80,
        ..Shutdown::default()
    });

    let outcome = run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(finishing))
        .expect("stdout failure is best effort");

    assert_eq!(outcome, RunOutcome::Returned);
}

#[test]
fn reports_persistence_failure_after_teardown_instead_of_a_handoff() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);
    let mut finishing = app_with_shutdown(
        events.clone(),
        Shutdown {
            handoff: Some(handoff("rust-session-123")),
            ..Shutdown::default()
        },
    );
    finishing.shutdown_failure = Some("InputOutput".to_owned());

    let outcome =
        run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(finishing)).expect("shutdown failure is handled");

    assert_eq!(outcome, RunOutcome::Exit(1));
    assert_eq!(
        captured.0.borrow().as_slice(),
        ["trogonai-agent: session save failed: InputOutput\n"]
    );
    assert!(captured.1.borrow().is_empty());
}

#[cfg(unix)]
#[test]
fn bounds_graceful_exit_sigint_suppression_to_handoff_lifetime() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);
    let mut finishing = app_with_shutdown(
        events.clone(),
        Shutdown {
            handoff: Some(handoff("rust-session-123")),
            resume_handoff_columns: 80,
            ..Shutdown::default()
        },
    );
    finishing.raise_sigint_during_shutdown = true;

    let outcome = run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(finishing))
        .expect("sigint during shutdown must not abort teardown");

    assert_eq!(outcome, RunOutcome::Returned);
    assert_eq!(
        captured.1.borrow().as_slice(),
        ["Continue session with: trogonai-agent --resume rust-session-123\n"]
    );

    let sigint_seen = Arc::new(AtomicBool::new(false));
    let test_registration =
        flag::register(SIGINT, Arc::clone(&sigint_seen)).expect("post-shutdown sigint handler installs");
    low_level::raise(SIGINT).expect("a post-shutdown sigint is delivered");
    assert!(sigint_seen.load(Ordering::SeqCst));
    low_level::unregister(test_registration);
}

#[test]
fn returns_failure_when_terminal_closure_cannot_save_the_session() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);
    let mut finishing = app_with_shutdown(
        events.clone(),
        Shutdown {
            handoff: Some(handoff("rust-session-123")),
            ..Shutdown::default()
        },
    );
    finishing.run_error = Some(InteractiveRunError::TerminalInputClosed);
    finishing.shutdown_failure = Some("InputOutput".to_owned());

    let outcome = run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(finishing))
        .expect("terminal closure with save failure is handled");

    assert_eq!(outcome, RunOutcome::Exit(1));
    assert_eq!(
        captured.0.borrow().as_slice(),
        ["trogonai-agent: session save failed: InputOutput\n"]
    );
    assert!(captured.1.borrow().is_empty());
}

#[test]
fn upgrade_relaunch_uses_only_a_validated_handoff_after_shutdown() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);
    let mut finishing = app(events);
    finishing.shutdown = Some(Shutdown {
        relaunch: Some(RelaunchRequest::new(PathBuf::from("/tmp/trogonai-upgraded"))),
        handoff: Some(handoff("rust-session-123")),
        ..Shutdown::default()
    });

    let outcome = run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(finishing))
        .expect("replacement failure maps to exit");

    assert_eq!(outcome, RunOutcome::Exit(1));
    assert_eq!(
        captured.2.borrow()[0],
        [
            "/tmp/trogonai-upgraded",
            "resume",
            "rust-session-123",
            "--upgrade-relaunch"
        ]
    );
    assert!(captured.0.borrow()[0].contains("relaunch failed: InvalidExe"));
}

#[test]
fn upgrade_never_relaunches_without_a_validated_handoff() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured: Captured = Default::default();
    let deps = deps(&events, &captured);
    let mut finishing = app(events);
    finishing.shutdown = Some(Shutdown {
        relaunch: Some(RelaunchRequest::new("/tmp/trogonai-upgraded")),
        ..Shutdown::default()
    });

    let outcome = run_interactive_with_deps(&mut launch(), false, &deps, |_| Ok(finishing))
        .expect("missing handoff is a handled exit");

    assert_eq!(outcome, RunOutcome::Exit(1));
    assert!(captured.2.borrow().is_empty());
    assert_eq!(captured.0.borrow().as_slice(), [MISSING_RELAUNCH_HANDOFF]);
}

#[test]
fn expected_session_startup_failures_map_to_stable_messages() {
    let captured: Captured = Default::default();
    let events = Rc::new(RefCell::new(Vec::new()));
    let deps = deps(&events, &captured);

    let outcome =
        run_interactive_with_deps::<App, _>(&mut launch(), false, &deps, |_| Err(InteractiveInitError::SessionBusy))
            .expect("session busy is handled");

    assert_eq!(outcome, RunOutcome::Exit(1));
    assert_eq!(captured.0.borrow().as_slice(), [SESSION_BUSY]);
    assert!(events.borrow().is_empty());
}
