//! Native foreground launcher composition.
//!
//! Configuration is read and validated before binding the control socket, launching the child with
//! [`run_launcher_tail`], and running the marker handshake through [`run_launcher_control`]. The
//! handshake decides whether the prepared terminal can be trusted.
//!
//! This composition owns terminal handoff because it can depend on the host capabilities, native
//! platform adapter, and terminal protocol together. Handoff and resume failures propagate as
//! [`LauncherRunError::HandoffFailed`]; spawn failures are reported as
//! [`StartupFailure::ShellUnavailable`].

use std::path::PathBuf;

use futures_executor::block_on;
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::foreground_child::{ForegroundChild, ForegroundChildError, ForegroundRace, ForegroundTerm};
use trogonai_harness_host::private_file::{PrivateFileError, PrivateFiles};
use trogonai_harness_host::private_listener::{PrivateListener, PrivateListenerError, PrivateListeners};
use trogonai_harness_host::process::Command;
use trogonai_harness_host::standard_input::{StandardInput, StandardInputError};
use trogonai_harness_host::standard_output::{StandardOutput, StandardOutputError};
use trogonai_harness_host::terminal_echo::TerminalEcho;
use trogonai_harness_host::terminal_session::TerminalSize;
use trogonai_harness_host_native::launcher_tail::{LauncherTailError, run_launcher_tail};
use trogonai_harness_host_native::standard_output::NativeStandardOutput;
use trogonai_harness_host_native::terminal_echo::NativeTerminalEcho;
use trogonai_harness_host_native::{
    BlockingTimer, NativeFileSystem, NativePrivateFiles, NativePrivateListeners, NativeStandardInput,
};
use trogonai_harness_terminal::native_session::{
    ControlKind, InvalidNativeLauncherConfigError, LauncherConfig, LauncherControlConfig, LauncherControlFailed,
    LauncherControlSeams, MAX_LAUNCHER_CONFIG_BYTES, StartupFailure, control_finished, run_launcher_control,
    validate_launcher_config, write_control_fd, write_private_launcher_file,
};

/// Everything [`run_launcher`] needs from the host besides the terminal it
/// is already attached to: the binder it uses before
/// [`LauncherControlSeams`] exists, plus exactly what that seam needs,
/// gathered the same way and passed straight through.
pub struct LauncherRunSeams<'a> {
    /// Binds the control socket at [`LauncherRunConfig::control_path`].
    pub listeners: &'a dyn PrivateListeners,
    /// Passed through to [`LauncherControlSeams::files`].
    pub files: &'a dyn FileSystem,
    /// Passed through to [`LauncherControlSeams::echo`].
    pub echo: &'a dyn TerminalEcho,
    /// Passed through to [`LauncherControlSeams::timer`].
    pub timer: &'a dyn Timer,
}

/// The platform-independent slice of a `LauncherConfig` this composition
/// needs, once its JSON parsing, path validation, and bootstrap/queued
/// command file writes have already happened elsewhere (see this module's
/// doc comment).
pub struct LauncherRunConfig {
    /// Where [`run_launcher`] binds the control socket, matching
    /// `LauncherConfig.control_path`.
    pub control_path: PathBuf,
    /// What every accepted marker frame must present, matching
    /// `LauncherConfig.control_nonce`.
    pub control_nonce: [u8; 32],
    /// Deleted once the launched shell reports itself ready, matching
    /// `LauncherConfig.bootstrap_path`.
    pub bootstrap_path: PathBuf,
    /// Deleted once a queued command is confirmed started; `None` when no
    /// command was queued, matching `LauncherConfig.command_path`.
    pub command_path: Option<PathBuf>,
    /// The terminal's size, matching `LauncherConfig.dimensions`.
    pub dimensions: TerminalSize,
    /// The command [`run_launcher_tail`] spawns, matching
    /// `LauncherConfig.argv` (with `.cwd` folded into
    /// [`trogonai_harness_host::process::Command`] itself).
    pub command: Command,
}

/// Whether `args` select the native terminal launcher process.
///
/// Kept as a separate predicate so the binary can preserve `mainC`'s
/// special-mode dispatch without opening standard input unless this exact
/// branch was selected.
#[must_use]
pub fn is_requested(args: &[String]) -> bool {
    trogonai_harness_terminal::native_session::is_launcher_mode(args)
}

/// Runs the native terminal launcher branch against this process's real host
/// capabilities.
///
/// # Errors
///
/// Returns a stable description of launcher configuration, private-file, or
/// terminal-control failure.
pub fn run_process() -> Result<(), String> {
    let mut stdin = NativeStandardInput::new();
    let mut output = NativeStandardOutput::new();
    let files = NativeFileSystem::new();
    let private_files = NativePrivateFiles::new();
    let listeners = NativePrivateListeners::new();
    let echo = NativeTerminalEcho::new();
    let timer = BlockingTimer;

    let config = block_on(read_launcher_config(&mut stdin)).map_err(|error| error.to_string())?;
    let run_config =
        block_on(write_launcher_config_files(&private_files, &config)).map_err(|error| error.to_string())?;
    let seams = LauncherRunSeams {
        listeners: &listeners,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    block_on(run_launcher(&seams, &run_config, &mut output, &mut stdin)).map_err(|error| error.to_string())
}

/// Why [`read_launcher_config`] could not produce a validated
/// [`LauncherConfig`] off the launcher's own stdin.
#[derive(Debug, thiserror::Error)]
pub enum ReadLauncherConfigError {
    /// The launcher's stdin closed before its length prefix or its
    /// configuration bytes arrived in full.
    #[error("the launcher's stdin closed before its configuration arrived")]
    Truncated,
    /// The launcher's stdin could not be read at all.
    #[error("the launcher's stdin could not be read: {0}")]
    Read(StandardInputError),
    /// The length prefix was zero, or over [`MAX_LAUNCHER_CONFIG_BYTES`].
    #[error("the launcher's configuration length prefix is zero or too large")]
    TooLarge,
    /// The configuration bytes are not valid JSON for a [`LauncherConfig`].
    #[error("the launcher's configuration is not valid JSON: {0}")]
    Malformed(String),
    /// The configuration parsed, but [`validate_launcher_config`] refused it.
    #[error(transparent)]
    Invalid(#[from] InvalidNativeLauncherConfigError),
}

/// Reads exactly `buffer.len()` bytes from `stdin`, matching `readExactFd`'s
/// own contract: a short read keeps reading, and end of stream before the
/// buffer fills is [`ReadLauncherConfigError::Truncated`].
async fn read_stdin_exact(stdin: &mut dyn StandardInput, buffer: &mut [u8]) -> Result<(), ReadLauncherConfigError> {
    let mut filled = 0;
    while filled < buffer.len() {
        let read = stdin
            .read(&mut buffer[filled..])
            .await
            .map_err(ReadLauncherConfigError::Read)?;
        if read == 0 {
            return Err(ReadLauncherConfigError::Truncated);
        }
        filled += read;
    }
    Ok(())
}

/// Reads, parses and validates a [`LauncherConfig`] off `stdin`: a 4-byte
/// little-endian length prefix, then that many bytes of JSON.
///
/// # Errors
///
/// Returns [`ReadLauncherConfigError`] for every way documented on that type.
pub async fn read_launcher_config(stdin: &mut dyn StandardInput) -> Result<LauncherConfig, ReadLauncherConfigError> {
    let mut length_bytes = [0u8; 4];
    read_stdin_exact(stdin, &mut length_bytes).await?;
    let config_len = u32::from_le_bytes(length_bytes) as usize;
    if config_len == 0 || config_len > MAX_LAUNCHER_CONFIG_BYTES {
        return Err(ReadLauncherConfigError::TooLarge);
    }

    let mut config_bytes = vec![0u8; config_len];
    read_stdin_exact(stdin, &mut config_bytes).await?;
    let config: LauncherConfig =
        serde_json::from_slice(&config_bytes).map_err(|error| ReadLauncherConfigError::Malformed(error.to_string()))?;
    validate_launcher_config(&config)?;
    Ok(config)
}

/// Writes `config`'s bootstrap script, and its queued command when one is
/// present, then folds the rest of `config` into the platform-independent
/// [`LauncherRunConfig`] [`run_launcher`] needs.
///
/// `config` is assumed already validated by [`read_launcher_config`], so the nonce is exactly 32 bytes, matching `trogonai-harness-terminal`'s own (crate-private) `CONTROL_NONCE_LEN`.
///
/// # Errors
///
/// Returns [`PrivateFileError`] when the bootstrap script or the queued
/// command could not be written.
pub async fn write_launcher_config_files(
    private_files: &dyn PrivateFiles,
    config: &LauncherConfig,
) -> Result<LauncherRunConfig, PrivateFileError> {
    let bootstrap_path = PathBuf::from(&config.bootstrap_path);
    write_private_launcher_file(private_files, &bootstrap_path, config.bootstrap.as_bytes()).await?;

    let command_path = config.command_path.as_ref().map(PathBuf::from);
    if let (Some(command_path), Some(command)) = (&command_path, &config.command) {
        write_private_launcher_file(private_files, command_path, command.as_bytes()).await?;
    }

    #[expect(
        clippy::expect_used,
        reason = "validate_launcher_config already checked the nonce length"
    )]
    let control_nonce = <[u8; 32]>::try_from(config.control_nonce.as_bytes())
        .expect("validate_launcher_config already checked the nonce length");

    let mut command = Command::new(config.argv[0].clone()).current_dir(config.cwd.clone());
    for arg in &config.argv[1..] {
        command = command.arg(arg.clone());
    }

    Ok(LauncherRunConfig {
        control_path: PathBuf::from(&config.control_path),
        control_nonce,
        bootstrap_path,
        command_path,
        dimensions: TerminalSize::new(config.dimensions.rows(), config.dimensions.columns()),
        command,
    })
}

/// Why [`run_launcher`] ended without a trusted terminal in the launched
/// command, and no report could be written to say so either.
#[derive(Debug, thiserror::Error)]
pub enum LauncherRunError {
    /// The control socket could not be bound.
    #[error("the control socket could not be bound: {0}")]
    ControlBind(PrivateListenerError),
    /// [`run_launcher_tail`] could not ready the terminal itself, separately
    /// from whether the command inside it could be started (see this
    /// module's doc comment for why only the latter is reported over
    /// `output`).
    #[error("the launcher tail could not ready the terminal: {0:?}")]
    Tail(LauncherTailError),
    /// The spawned child could not be handed the terminal, or resumed once
    /// it was (see this module's doc comment for why this propagates
    /// rather than being reported over `output`).
    #[error("the terminal could not be handed to the launched command: {0}")]
    HandoffFailed(ForegroundChildError),
    #[error("the launched command could not be waited on: {0}")]
    /// The foreground command could not be waited on after terminal handoff.
    Wait(ForegroundChildError),
    /// A `prepared`, `startup_failed`, `command_exited`, `command_signal` or
    /// `invalid_term` frame could not be written.
    #[error("a control frame could not be written: {0}")]
    Report(StandardOutputError),
}

/// Binds the control socket, hands the terminal to a freshly spawned
/// `config.command`, and runs the marker handshake that decides whether it
/// can be trusted.
///
/// # Errors
///
/// Returns [`LauncherRunError`] for every way this can end without either a
/// trusted terminal or a written report of why not: see this module's doc
/// comment for exactly which failures are reported over `output` instead.
pub async fn run_launcher(
    seams: &LauncherRunSeams<'_>,
    config: &LauncherRunConfig,
    output: &mut dyn StandardOutput,
    stdin: &mut dyn StandardInput,
) -> Result<(), LauncherRunError> {
    let listener = seams
        .listeners
        .bind(&config.control_path)
        .await
        .map_err(LauncherRunError::ControlBind)?;

    let mut child = match run_launcher_tail(config.dimensions, config.command.clone()) {
        Ok(child) => child,
        Err(LauncherTailError::SpawnFailed(_)) => {
            return report_startup_failed(output, StartupFailure::ShellUnavailable).await;
        }
        Err(err) => return Err(LauncherRunError::Tail(err)),
    };

    run_prepared_launcher(seams, config, listener.as_ref(), child.as_mut(), output, stdin).await
}

/// Everything from an already-spawned, already-readied child onward: handing
/// it the terminal, reporting [`ControlKind::Prepared`], running the marker
/// handshake, and judging `trusted_term`.
///
/// Split out from [`run_launcher`] so it can be tested against a scripted
/// [`ForegroundChild`] and [`PrivateListener`] without going anywhere near
/// [`run_launcher_tail`]'s real `setsid`/`TIOCSCTTY` sequence, the same way
/// `tmux_session`'s own `run_launcher` splits its spawn from
/// `run_prepared_launcher`.
async fn run_prepared_launcher(
    seams: &LauncherRunSeams<'_>,
    config: &LauncherRunConfig,
    listener: &dyn PrivateListener,
    child: &mut dyn ForegroundChild,
    output: &mut dyn StandardOutput,
    stdin: &mut dyn StandardInput,
) -> Result<(), LauncherRunError> {
    if let Err(err) = child.hand_terminal().await {
        child.terminate().await;
        return Err(LauncherRunError::HandoffFailed(err));
    }
    if let Err(err) = child.resume().await {
        child.terminate().await;
        return Err(LauncherRunError::HandoffFailed(err));
    }

    write_control_fd(output, ControlKind::Prepared, 0)
        .await
        .map_err(LauncherRunError::Report)?;

    let control_seams = LauncherControlSeams {
        listener,
        files: seams.files,
        echo: seams.echo,
        timer: seams.timer,
    };
    let control_config = LauncherControlConfig {
        control_path: config.control_path.clone(),
        bootstrap_path: config.bootstrap_path.clone(),
        nonce: config.control_nonce,
        command_path: config.command_path.clone(),
        child_pid: u32::try_from(child.pid().get()).unwrap_or(0),
    };
    let has_queued_command = config.command_path.is_some();

    let outcome = match run_launcher_control(&control_seams, &control_config, child, output, stdin).await {
        Ok(outcome) => outcome,
        Err(LauncherControlFailed) => {
            return report_startup_failed(output, StartupFailure::ControlFailed).await;
        }
    };

    if control_finished(outcome.phase, has_queued_command) {
        let term = match outcome.watcher_term {
            Some(term) => term.map_err(LauncherRunError::Wait)?,
            None => child
                .wait(ForegroundRace::ReadOrWrite)
                .await
                .map_err(LauncherRunError::Wait)?,
        };
        report_command_term(output, term).await
    } else {
        report_startup_failed(output, StartupFailure::ProfileFailed).await
    }
}

/// Writes a [`ControlKind::StartupFailed`] frame naming `failure`, folding a
/// write failure into [`LauncherRunError::Report`].
async fn report_startup_failed(
    output: &mut dyn StandardOutput,
    failure: StartupFailure,
) -> Result<(), LauncherRunError> {
    write_control_fd(output, ControlKind::StartupFailed, failure as u32)
        .await
        .map_err(LauncherRunError::Report)
}

/// Writes the final `command_exited`, `command_signal` or `invalid_term`
/// frame for a trusted terminal's own launched command, once it has ended.
async fn report_command_term(output: &mut dyn StandardOutput, term: ForegroundTerm) -> Result<(), LauncherRunError> {
    let (kind, value) = match term {
        ForegroundTerm::Exited(code) => (ControlKind::CommandExited, code as u32),
        ForegroundTerm::Signaled(signal) => (ControlKind::CommandSignal, signal as u32),
        ForegroundTerm::Unknown(_) => (ControlKind::InvalidTerm, 0),
    };
    write_control_fd(output, kind, value)
        .await
        .map_err(LauncherRunError::Report)
}

#[cfg(test)]
#[path = "launcher/tests.rs"]
mod launcher_tests;
