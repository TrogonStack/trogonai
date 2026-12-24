//! Interactive bootstrap orchestration from `bootstrapInteractiveApp`.
//!
//! Catalog loading stays with the caller; this module wires terminal mode,
//! recording, theme, and viewport setup through host traits so `trogonai-harness-agent`
//! does not depend on `trogonai-harness-tui`.

use thiserror::Error;
use trogonai_harness_host::abnormal_exit::{AbnormalExitHandlers, supports_terminal_job_control};
use trogonai_harness_host::terminal_mode::{RawTerminalMode, TerminalMode, TerminalModeError};
use trogonai_harness_host::terminal_output::TerminalOutputError;
use trogonai_harness_host::terminal_resize::{TerminalResize, TerminalResizeError, TerminalResizes};
use trogonai_harness_host::{Environment, Target, TerminalTitle};
use trogonai_harness_types::{Layout, Metrics};

use crate::startup_state::StartupState;

use super::InteractiveTerminalState;
use super::{
    LifecycleShellHost, credential_onboarding_disabled, enable_interactive_terminal_modes,
    install_abnormal_exit_handlers, prepare_startup_viewport, shutdown_interactive_shell,
};

/// Cursor position read while preparing the launch viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchCursor {
    /// One-based row.
    pub row: u16,
    /// One-based column.
    pub col: u16,
}

/// Why interactive bootstrap could not finish.
#[derive(Debug, Error)]
pub enum BootstrapError {
    /// Standard input and output are not both a terminal.
    #[error("NotATerminal")]
    NotATerminal,
    /// Session recording could not start.
    #[error("RecordingStartFailed")]
    RecordingStartFailed,
    /// Raw mode could not be entered.
    #[error(transparent)]
    TerminalMode(#[from] TerminalModeError),
    /// Resize notifications could not be installed.
    #[error(transparent)]
    Resize(#[from] TerminalResizeError),
    /// A lifecycle terminal write failed.
    #[error(transparent)]
    TerminalOutput(#[from] TerminalOutputError),
    /// The terminal layout could not be queried.
    #[error("UnableToReadTerminalSize")]
    UnableToReadTerminalSize,
}

/// Configuration for the terminal half of interactive bootstrap.
pub struct BootstrapInteractiveConfig<'a, S> {
    /// Shell runtime the bootstrap initializes.
    pub shell: &'a mut S,
    /// Metrics updated by lifecycle terminal writes.
    pub metrics: &'a mut Metrics,
    /// Footer rows reserved below the transcript band.
    pub footer_rows: u16,
    /// Minimum body rows to reserve at startup.
    pub startup_min_body_rows: u16,
    /// Whether startup recording was requested.
    pub record_requested: bool,
    /// Version string recorded with a session tape, when recording.
    pub trogonai_version: &'a str,
}

/// Session tape configuration and teardown during bootstrap/shutdown.
pub trait LifecycleRecording {
    /// Configures recording from the process environment.
    fn configure_from_env(
        &mut self,
        workspace_root: &str,
        cols: u16,
        rows: u16,
        trogonai_version: &str,
        record_requested: bool,
    ) -> Result<(), BootstrapError>;

    /// Stops an active recording, if any.
    fn shutdown(&mut self);
}

/// Terminal-side hooks bootstrap needs beyond raw mode itself.
pub trait LifecycleBootstrapTerminal {
    /// Whether both standard streams are a terminal.
    fn ensure_interactive(&self) -> Result<(), TerminalModeError>;

    /// Starts watching terminal resizes until the watch is dropped.
    fn install_resize_watch(
        &mut self,
        resize: &dyn TerminalResize,
    ) -> Result<Box<dyn TerminalResizes>, TerminalResizeError>;

    /// Reads the terminal layout after raw mode is enabled.
    fn query_layout(&mut self, footer_rows: u16) -> Result<Layout, BootstrapError>;

    /// Reads the cursor position, or returns a fallback when unavailable.
    fn query_cursor_position(&mut self) -> Result<LaunchCursor, BootstrapError>;
}

/// Shell-side hooks bootstrap needs beyond [`LifecycleShellHost`].
pub trait LifecycleBootstrapShell: LifecycleShellHost {
    /// Detects whether synchronized updates are supported.
    fn detect_sync_updates_enabled(&self) -> bool;

    /// Detects whether history reset should use RIS.
    fn detect_history_reset_uses_ris(&self) -> bool;

    /// Initializes transcript backing storage.
    fn init_backing(&mut self) -> Result<(), TerminalOutputError>;

    /// Enables the shadow VT grid used for frame diffs.
    fn enable_shadow_vt(&mut self) -> Result<(), TerminalOutputError>;

    /// Applies startup feature detection results.
    fn set_sync_updates_enabled(&mut self, enabled: bool);

    /// Applies history-reset detection results.
    fn set_history_reset_uses_ris(&mut self, enabled: bool);

    /// Initializes the footer viewport with reserved body rows.
    fn init_viewport_with_reserved_rows(
        &mut self,
        metrics: &mut Metrics,
        launch_start_row: u16,
        reserved_rows: u16,
    ) -> Result<(), TerminalOutputError>;

    /// Initializes theme support from the environment and terminal.
    fn init_theme(&mut self) -> Result<(), BootstrapError>;

    /// Whether automatic theme monitoring should stay enabled.
    fn set_theme_monitor_enabled(&mut self, enabled: bool);

    /// Returns `true` when an explicit theme override disables monitoring.
    fn explicit_theme_override_active(&self) -> bool {
        false
    }
}

/// Minimal layout used until the first real terminal query completes.
#[must_use]
pub const fn bootstrap_minimal_layout() -> Layout {
    Layout::from_geometry(1, 1, 1, 1, 1, 1, 1)
}

/// Boots an interactive session after catalog startup state is loaded.
#[allow(clippy::too_many_arguments)]
pub fn bootstrap_interactive_app<S, T>(
    state: &mut StartupState,
    cfg: BootstrapInteractiveConfig<'_, S>,
    terminal: &mut T,
    terminal_mode: &dyn TerminalMode,
    raw_mode: &mut Option<Box<dyn RawTerminalMode>>,
    resize_watch: &mut Option<Box<dyn TerminalResizes>>,
    resize: &dyn TerminalResize,
    abnormal_exit: &mut dyn AbnormalExitHandlers,
    recording: &mut dyn LifecycleRecording,
    title: &dyn TerminalTitle,
    environment: &dyn Environment,
    tmux: Option<&str>,
) -> Result<(), BootstrapError>
where
    S: LifecycleBootstrapShell,
    T: LifecycleBootstrapTerminal,
{
    terminal.ensure_interactive()?;
    *raw_mode = Some(terminal_mode.enter_raw()?);

    cfg.shell
        .set_sync_updates_enabled(cfg.shell.detect_sync_updates_enabled());
    cfg.shell
        .set_history_reset_uses_ris(cfg.shell.detect_history_reset_uses_ris());
    cfg.shell.set_layout(bootstrap_minimal_layout());
    cfg.shell.init_backing()?;

    state.credential_onboarding_skipped = credential_onboarding_disabled(environment);

    if let Some(raw) = raw_mode.as_mut() {
        raw.reapply()?;
    }
    *resize_watch = Some(terminal.install_resize_watch(resize)?);
    if supports_terminal_job_control(Target::current()) {
        install_abnormal_exit_handlers(abnormal_exit, tmux);
    }

    let layout = terminal.query_layout(cfg.footer_rows)?;
    cfg.shell.set_layout(layout);

    if let Err(error) = recording.configure_from_env(
        state.workspace_root.as_path().to_str().unwrap_or(""),
        layout.cols(),
        layout.rows(),
        cfg.trogonai_version,
        cfg.record_requested,
    ) {
        shutdown_interactive_shell(
            &mut InteractiveTerminalState::default(),
            cfg.shell,
            cfg.metrics,
            raw_mode,
            resize_watch,
            abnormal_exit,
            title,
            recording,
            tmux,
        );
        return Err(error);
    }

    cfg.shell.enable_shadow_vt()?;
    cfg.shell.init_theme()?;
    cfg.shell
        .set_theme_monitor_enabled(!cfg.shell.explicit_theme_override_active());

    let cursor = terminal.query_cursor_position().unwrap_or(LaunchCursor {
        row: layout.content_bottom(),
        col: 1,
    });
    let mut launch_start_row = cursor.row;
    if cursor.col > 1 && launch_start_row < layout.rows() {
        launch_start_row += 1;
    }
    let effective_startup_min_body_rows = prepare_startup_viewport(
        cfg.shell,
        cfg.metrics,
        &mut launch_start_row,
        cfg.startup_min_body_rows,
        state.startup_scrollback,
    )?;
    enable_interactive_terminal_modes(cfg.shell, cfg.metrics, tmux)?;
    cfg.shell
        .init_viewport_with_reserved_rows(cfg.metrics, launch_start_row, effective_startup_min_body_rows)?;
    Ok(())
}
