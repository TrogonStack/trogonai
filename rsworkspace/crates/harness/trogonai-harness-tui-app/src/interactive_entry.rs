//! Interactive application lifecycle driven by the process entry.
//!
//! This is the typed counterpart of `app_entry_runtime.runInteractiveWithDeps`.

use std::fmt::Display;
use std::path::Path;
use std::rc::Rc;
#[cfg(unix)]
use std::{os::unix::process::CommandExt as _, process::Command};

use trogonai_harness_interaction::app_session_runtime::ResumeHandoff;
use trogonai_harness_upgrade::RelaunchRequest;

use trogonai_harness_cli::entry::{BeforeInteractiveResult, RunOutcome};
use trogonai_harness_cli::surface::parse::InteractiveLaunch;

mod constants;
mod graceful_exit_sigint;

use constants::{
    INVALID_SESSION, MISSING_RELAUNCH_HANDOFF, NO_SAVED_SESSIONS, NOT_A_TERMINAL, ONE_OFF_NOT_RESUMABLE,
    RECORDING_START_FAILED, SESSION_BUSY, SESSION_LOCK_UNSUPPORTED, SESSION_NOT_FOUND, SESSION_UPDATING,
    TERMINAL_TOO_SMALL, UNSUPPORTED_SESSION,
};
use graceful_exit_sigint::GracefulExitSigintGuard;

/// An expected refusal while constructing the interactive application, or an
/// unexpected error whose identity must be returned to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InteractiveInitError<E> {
    /// Standard input or output is not an interactive terminal.
    NotATerminal,
    /// The terminal cannot fit the minimum application frame.
    TerminalTooSmallError,
    /// Terminal recording could not be initialized.
    RecordingStartFailed,
    /// A resume picker was requested but no sessions exist.
    NoSavedSessions,
    /// The requested saved session does not exist.
    SessionNotFound,
    /// Another process currently owns the saved session.
    SessionBusy,
    /// The filesystem cannot provide the required session lock.
    SessionLockUnsupported,
    /// The session authority boundary is temporarily unavailable.
    SessionAuthorityBoundaryUnavailable,
    /// The session commit boundary is temporarily unavailable.
    SessionCommitBoundaryUnavailable,
    /// A one-off child session cannot be resumed.
    OneOffSessionNotResumable,
    /// The saved session cannot be decoded.
    InvalidSessionFormat,
    /// The saved session uses a schema this build cannot read.
    UnsupportedSessionSchema,
    /// A stable configuration failure message.
    Config(String),
    /// Any initialization error not handled as an expected refusal.
    Unexpected(E),
}

/// What ended the application's terminal loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InteractiveRunError<E> {
    /// The input stream ended; cleanup runs, but no failure is printed and no
    /// resume handoff is offered.
    TerminalInputClosed,
    /// Any other failure, returned after terminal release and reporting.
    Unexpected(E),
}

/// Values captured during orderly application shutdown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shutdown {
    /// Installed executable that should replace this process.
    pub relaunch: Option<RelaunchRequest>,
    /// Validated durable session the replacement can resume.
    pub handoff: Option<ResumeHandoff>,
    /// Terminal width captured before releasing terminal ownership.
    pub resume_handoff_columns: u16,
    /// Session persistence failure reported after teardown.
    pub failure: Option<String>,
}

/// Application lifecycle effects owned by the interactive composition root.
pub trait InteractiveApplication {
    /// Error produced by application initialization or execution.
    type Error: Display;

    /// Starts MCP server discovery.
    fn start_mcp_discovery(&mut self) {}
    /// Rebinds session-owned services after application initialization.
    fn rebind_after_init(&mut self) {}
    /// Starts reconciliation needed by a resumed session.
    fn start_resumed_session_warmup(&mut self) {}

    /// Applies host notification configuration before the terminal loop.
    ///
    /// # Errors
    ///
    /// Returns the underlying application error.
    fn configure_notifications(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Plays the configured startup cue.
    fn play_startup_sound(&mut self) {}
    /// Starts the automatic upgrade service.
    fn start_auto_upgrade(&mut self) {}
    /// Starts workspace file indexing.
    fn start_file_index(&mut self) {}
    /// Starts model-catalog cache warmup.
    fn start_model_cache_warmup(&mut self) {}

    /// Runs the terminal loop.
    ///
    /// # Errors
    ///
    /// Distinguishes terminal-input closure from a reportable application
    /// failure.
    fn run(&mut self) -> Result<(), InteractiveRunError<Self::Error>>;

    /// Restores the terminal. Implementations must make this idempotent.
    fn release_terminal(&mut self);

    /// Finishes session persistence and returns post-terminal actions.
    fn shutdown(&mut self) -> Shutdown;

    /// Takes a pending upgrade relaunch before shutdown persistence runs.
    ///
    /// The default returns nothing; production applications override this so
    /// SIGINT suppression can skip upgrade relaunches.
    fn take_upgrade_relaunch_request(&mut self) -> Option<RelaunchRequest> {
        None
    }

    /// Formats the resume handoff for the terminal width captured before
    /// shutdown. Returning `None` suppresses a handoff that could not be
    /// formatted.
    fn format_resume_handoff(session_id: &str, _terminal_columns: u16) -> Option<String> {
        Some(format!("Continue session with: trogonai-agent --resume {session_id}\n"))
    }
}

/// Starts the application's prompt worker.
pub type StartInteractiveWorker<A> = Rc<dyn Fn(&mut A) -> Result<(), <A as InteractiveApplication>::Error>>;

/// Best-effort terminal writer.
pub type InteractiveWriter = Rc<dyn Fn(&str) -> Result<(), String>>;

/// Best-effort unexpected-error formatter.
pub type InteractiveErrorFormatter<A> = Rc<dyn Fn(&<A as InteractiveApplication>::Error) -> Option<String>>;

/// Native process replacement used after an upgrade.
pub type InteractiveProcessReplacement = Rc<dyn Fn(&Path, &[String]) -> Result<(), String>>;

/// Native effects used around an interactive application.
pub struct InteractiveDeps<A: InteractiveApplication> {
    /// Starts prompt work after every startup service is available.
    pub start_worker: StartInteractiveWorker<A>,
    /// Writes best-effort diagnostics.
    pub write_stderr: InteractiveWriter,
    /// Writes best-effort post-shutdown handoff instructions.
    pub write_stdout: InteractiveWriter,
    /// Formats an unexpected application error, or suppresses reporting.
    pub format_unexpected_error: InteractiveErrorFormatter<A>,
    /// Replaces this process with an installed executable.
    pub replace_process: InteractiveProcessReplacement,
}

/// Runs the complete app-entry decision and maps its outcome to a process exit
/// code without terminating the embedding process.
///
/// Rust returns the code to `main` instead of calling `std.process.exit`, so
/// stack cleanup still runs.
///
/// # Errors
///
/// Returns an unexpected interactive initialization or execution error.
pub fn run<A, F>(before: BeforeInteractiveResult, deps: &InteractiveDeps<A>, initialize: F) -> Result<u8, A::Error>
where
    A: InteractiveApplication,
    F: FnOnce(&mut InteractiveLaunch) -> Result<A, InteractiveInitError<A::Error>>,
{
    Ok(match run_with_deps(before, deps, initialize)? {
        RunOutcome::Returned => 0,
        RunOutcome::Exit(code) => code,
    })
}

/// Continues the complete app entry after CLI dispatch has decided whether an
/// interactive application is needed.
///
/// This is the typed counterpart of `app_entry_runtime.runWithDeps`: handled
/// CLI outcomes return without constructing an application, while an
/// interactive launch is moved into the lifecycle driver.
///
/// # Errors
///
/// Returns an unexpected interactive initialization or execution error.
pub fn run_with_deps<A, F>(
    before: BeforeInteractiveResult,
    deps: &InteractiveDeps<A>,
    initialize: F,
) -> Result<RunOutcome, A::Error>
where
    A: InteractiveApplication,
    F: FnOnce(&mut InteractiveLaunch) -> Result<A, InteractiveInitError<A::Error>>,
{
    match before {
        BeforeInteractiveResult::Interactive(mut launch) => {
            let resume_requested = launch.requested_resume.is_some();
            run_interactive_with_deps(&mut launch, resume_requested, deps, initialize)
        }
        BeforeInteractiveResult::Returned => Ok(RunOutcome::Returned),
        BeforeInteractiveResult::Exit(code) => Ok(RunOutcome::Exit(code)),
    }
}

/// A successful replacement never returns.
///
/// # Errors
///
/// Returns the platform launch error when replacement fails, or an unsupported
/// error on targets without Unix `exec`.
pub fn replace_process_default(path: &Path, args: &[String]) -> Result<(), String> {
    #[cfg(unix)]
    {
        let mut command = Command::new(path);
        command.args(args.get(1..).unwrap_or_default());
        Err(command.exec().to_string())
    }

    #[cfg(not(unix))]
    {
        let _ = (path, args);
        Err("process replacement is unavailable on this target".to_owned())
    }
}

/// `initialize` receives the owned launch so the concrete application can take
/// resume targets and launch modifiers without this generic driver knowing
/// their representation.
///
/// # Errors
///
/// Returns an unexpected initialization, startup, worker, or run error after
/// restoring the terminal and attempting to report it.
pub fn run_interactive_with_deps<A, F>(
    launch: &mut InteractiveLaunch,
    resume_requested: bool,
    deps: &InteractiveDeps<A>,
    initialize: F,
) -> Result<RunOutcome, A::Error>
where
    A: InteractiveApplication,
    F: FnOnce(&mut InteractiveLaunch) -> Result<A, InteractiveInitError<A::Error>>,
{
    run_interactive_mode_with_deps(InteractiveMode::Active, launch, resume_requested, deps, initialize)
}

/// Runs the single-threaded interactive lifecycle without native startup
/// services, worker-thread startup, relaunch, or resume-handoff output.
///
/// # Errors
///
/// Returns an unexpected initialization or run error after restoring the
/// terminal.
pub fn run_interactive_cooperative_with_deps<A, F>(
    launch: &mut InteractiveLaunch,
    deps: &InteractiveDeps<A>,
    initialize: F,
) -> Result<RunOutcome, A::Error>
where
    A: InteractiveApplication,
    F: FnOnce(&mut InteractiveLaunch) -> Result<A, InteractiveInitError<A::Error>>,
{
    run_interactive_mode_with_deps(InteractiveMode::Cooperative, launch, false, deps, initialize)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InteractiveMode {
    Active,
    Cooperative,
}

fn run_interactive_mode_with_deps<A, F>(
    mode: InteractiveMode,
    launch: &mut InteractiveLaunch,
    resume_requested: bool,
    deps: &InteractiveDeps<A>,
    initialize: F,
) -> Result<RunOutcome, A::Error>
where
    A: InteractiveApplication,
    F: FnOnce(&mut InteractiveLaunch) -> Result<A, InteractiveInitError<A::Error>>,
{
    let mut app = match initialize(launch) {
        Ok(app) => app,
        Err(error) => return handle_init_error(error, deps),
    };

    if mode == InteractiveMode::Active {
        app.start_mcp_discovery();
        app.rebind_after_init();
        if resume_requested {
            app.start_resumed_session_warmup();
        }

        if let Err(error) = app.configure_notifications() {
            let _ = app.shutdown();
            return Err(error);
        }
        app.play_startup_sound();
        app.start_auto_upgrade();
        app.start_file_index();

        if let Err(error) = (deps.start_worker)(&mut app) {
            app.release_terminal();
            report_unexpected(deps, &error);
            report_shutdown_failure_if_present(deps, finish_shutdown(mode, &mut app));
            return Err(error);
        }
        app.start_model_cache_warmup();
    }

    match app.run() {
        Ok(()) => {}
        Err(InteractiveRunError::TerminalInputClosed) => {
            app.release_terminal();
            let shutdown = finish_shutdown(mode, &mut app);
            if let Some(failure) = shutdown.failure.as_deref() {
                report_shutdown_failure(deps, failure);
                return Ok(RunOutcome::Exit(1));
            }
            return Ok(RunOutcome::Returned);
        }
        Err(InteractiveRunError::Unexpected(error)) => {
            app.release_terminal();
            report_unexpected(deps, &error);
            report_shutdown_failure_if_present(deps, finish_shutdown(mode, &mut app));
            return Err(error);
        }
    }

    let pending_relaunch = app.take_upgrade_relaunch_request();
    let _sigint_guard = GracefulExitSigintGuard::install(mode == InteractiveMode::Active && pending_relaunch.is_none());
    let shutdown = app.shutdown();
    if mode == InteractiveMode::Cooperative {
        return Ok(RunOutcome::Returned);
    }
    if let Some(failure) = shutdown.failure.as_deref() {
        report_shutdown_failure(deps, failure);
        return Ok(RunOutcome::Exit(1));
    }
    if let Some(request) = pending_relaunch {
        let Some(handoff) = shutdown.handoff else {
            let _ = (deps.write_stderr)(MISSING_RELAUNCH_HANDOFF);
            return Ok(RunOutcome::Exit(1));
        };
        let session_id = handoff.session_id().as_str();
        let args = vec![
            request.executable_path().to_string_lossy().into_owned(),
            "resume".to_owned(),
            session_id.to_owned(),
            "--upgrade-relaunch".to_owned(),
        ];
        if let Err(error) = (deps.replace_process)(request.executable_path(), &args) {
            let _ = (deps.write_stderr)(&format!(
                "trogonai-agent: upgrade installed, but relaunch failed: {error}\nContinue session with: trogonai-agent --resume {session_id}\n"
            ));
        }
        return Ok(RunOutcome::Exit(1));
    }

    if let Some(handoff) = shutdown.handoff
        && let Some(message) = A::format_resume_handoff(handoff.session_id().as_str(), shutdown.resume_handoff_columns)
    {
        let _ = (deps.write_stdout)(&message);
    }
    Ok(RunOutcome::Returned)
}

fn finish_shutdown<A: InteractiveApplication>(mode: InteractiveMode, app: &mut A) -> Shutdown {
    let pending_relaunch = app.take_upgrade_relaunch_request();
    let _sigint_guard = GracefulExitSigintGuard::install(mode == InteractiveMode::Active && pending_relaunch.is_none());
    app.shutdown()
}

fn report_shutdown_failure<A: InteractiveApplication>(deps: &InteractiveDeps<A>, failure: &str) {
    let message = format!("trogonai-agent: session save failed: {failure}\n");
    let _ = (deps.write_stderr)(&message);
}

fn report_shutdown_failure_if_present<A: InteractiveApplication>(deps: &InteractiveDeps<A>, shutdown: Shutdown) {
    if let Some(failure) = shutdown.failure.as_deref() {
        report_shutdown_failure(deps, failure);
    }
}

fn handle_init_error<A: InteractiveApplication>(
    error: InteractiveInitError<A::Error>,
    deps: &InteractiveDeps<A>,
) -> Result<RunOutcome, A::Error> {
    if let InteractiveInitError::Config(message) = &error {
        let _ = (deps.write_stderr)(&format!("trogonai-agent: {message}\n"));
        return Ok(RunOutcome::Exit(1));
    }
    let (message, outcome) = match error {
        InteractiveInitError::NotATerminal => (NOT_A_TERMINAL, RunOutcome::Exit(1)),
        InteractiveInitError::TerminalTooSmallError => (TERMINAL_TOO_SMALL, RunOutcome::Returned),
        InteractiveInitError::RecordingStartFailed => (RECORDING_START_FAILED, RunOutcome::Exit(1)),
        InteractiveInitError::NoSavedSessions => (NO_SAVED_SESSIONS, RunOutcome::Exit(1)),
        InteractiveInitError::SessionNotFound => (SESSION_NOT_FOUND, RunOutcome::Exit(1)),
        InteractiveInitError::SessionBusy => (SESSION_BUSY, RunOutcome::Exit(1)),
        InteractiveInitError::SessionLockUnsupported => (SESSION_LOCK_UNSUPPORTED, RunOutcome::Exit(1)),
        InteractiveInitError::SessionAuthorityBoundaryUnavailable
        | InteractiveInitError::SessionCommitBoundaryUnavailable => (SESSION_UPDATING, RunOutcome::Exit(1)),
        InteractiveInitError::OneOffSessionNotResumable => (ONE_OFF_NOT_RESUMABLE, RunOutcome::Exit(1)),
        InteractiveInitError::InvalidSessionFormat => (INVALID_SESSION, RunOutcome::Exit(1)),
        InteractiveInitError::UnsupportedSessionSchema => (UNSUPPORTED_SESSION, RunOutcome::Exit(1)),
        InteractiveInitError::Config(_) => unreachable!("config errors returned above"),
        InteractiveInitError::Unexpected(error) => {
            report_unexpected(deps, &error);
            return Err(error);
        }
    };
    let _ = (deps.write_stderr)(message);
    Ok(outcome)
}

fn report_unexpected<A: InteractiveApplication>(deps: &InteractiveDeps<A>, error: &A::Error) {
    if let Some(message) = (deps.format_unexpected_error)(error) {
        let _ = (deps.write_stderr)(&message);
    }
}

#[cfg(test)]
mod tests;
