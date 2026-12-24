//! Interactive terminal lifecycle orchestration.

mod bootstrap;
mod constants;
mod io;
mod sequences;

use std::sync::Arc;

use thiserror::Error;
use trogonai_harness_host::abnormal_exit::{AbnormalExitHandlers, supports_terminal_job_control};
use trogonai_harness_host::job_control::JobControl;
use trogonai_harness_host::secrets::SecretStore;
use trogonai_harness_host::terminal_mode::RawTerminalMode;
use trogonai_harness_host::terminal_output::TerminalOutputError;
use trogonai_harness_host::terminal_resize::TerminalResizes;
use trogonai_harness_host::{Environment, Target, TerminalTitle};
use trogonai_harness_output::Depth as TranscriptDepth;
use trogonai_harness_types::{Layout, Metrics};

pub use bootstrap::{
    BootstrapError, BootstrapInteractiveConfig, LaunchCursor, LifecycleBootstrapShell, LifecycleBootstrapTerminal,
    LifecycleRecording, bootstrap_interactive_app, bootstrap_minimal_layout,
};
pub use io::{LifecycleFrameRecorder, enable_shadow_vt, write_lifecycle_terminal_bytes};
pub use sequences::{
    ABNORMAL_EXIT_RESTORE_SEQUENCE, ALTERNATE_MOUSE_TRACKING_ENTER_SEQUENCE, ALTERNATE_MOUSE_TRACKING_LEAVE_SEQUENCE,
    ALTERNATE_SCREEN_ENTER_SEQUENCE, TERMINAL_TAKEOVER_RESET_SEQUENCE, TMUX_ABNORMAL_EXIT_RESTORE_SEQUENCE,
    abnormal_exit_restore_sequence, alternate_screen_leave_sequence, interactive_mode_enable_sequence,
    move_cursor_sequence, normal_exit_restore_sequence,
};

/// Which alternate-screen view owns the terminal buffer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AlternateScreenOwner {
    /// No alternate screen is active.
    #[default]
    None,
    /// A file-approval screen owns the buffer.
    FileApproval,
    /// The full-transcript viewer owns the buffer.
    FullTranscript,
    /// The skills catalog menu owns the buffer.
    CatalogMenu,
    /// The subagent manager owns the buffer.
    SubagentManager,
    /// A durable terminal session owns the buffer.
    TerminalSession,
}

/// Terminal-side alternate-screen state the lifecycle module coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InteractiveTerminalState {
    /// Which screen currently owns the alternate buffer.
    pub alternate_screen_owner: AlternateScreenOwner,
    /// Layout identity carried while an alternate screen is active.
    pub alternate_frame_layout_id: u64,
    /// Whether mouse reporting was enabled for the active alternate screen.
    pub alternate_mouse_tracking_active: bool,
}

impl InteractiveTerminalState {
    /// Whether the file-approval screen owns the alternate buffer.
    #[must_use]
    pub const fn file_approval_screen_active(self) -> bool {
        matches!(self.alternate_screen_owner, AlternateScreenOwner::FileApproval)
    }

    /// Whether the full-transcript screen owns the alternate buffer.
    #[must_use]
    pub const fn full_transcript_screen_active(self) -> bool {
        matches!(self.alternate_screen_owner, AlternateScreenOwner::FullTranscript)
    }

    /// Whether the catalog menu owns the alternate buffer.
    #[must_use]
    pub const fn catalog_menu_screen_active(self) -> bool {
        matches!(self.alternate_screen_owner, AlternateScreenOwner::CatalogMenu)
    }

    /// Whether the subagent manager owns the alternate buffer.
    #[must_use]
    pub const fn subagent_manager_screen_active(self) -> bool {
        matches!(self.alternate_screen_owner, AlternateScreenOwner::SubagentManager)
    }

    /// Whether a durable terminal session owns the alternate buffer.
    #[must_use]
    pub const fn terminal_session_screen_active(self) -> bool {
        matches!(self.alternate_screen_owner, AlternateScreenOwner::TerminalSession)
    }
}

/// Full-transcript steady state across terminal ownership and projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullTranscriptLifecycleState {
    /// Neither terminal nor projection is active.
    Inactive,
    /// Terminal and projection are both active.
    Active,
    /// Only the terminal alternate screen is active.
    TerminalOnly,
    /// Only the transcript projection is active.
    ProjectionOnly,
}

/// Frame transition for restoring approval inline without leaving ownership
/// armed until commit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ApprovalInlineRestoreTransition {
    /// No transition.
    #[default]
    None,
    /// Leave the alternate screen before repainting the normal screen.
    RestoreNormalScreen {
        /// Whether mouse tracking also needs to be disabled.
        mouse_tracking_active: bool,
    },
}

/// How closing full transcript should restore the primary band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullTranscriptPrimaryRestore {
    /// Transcript content changed while full transcript was open.
    Changed,
    /// Content changed and geometry or reset state needs repair.
    ChangedResized,
    /// Primary band can be retained unchanged.
    Exact,
    /// Geometry changed but content did not.
    Resized,
}

/// Configuration for bootstrapping an interactive app session.
pub struct BootstrapConfig<'a, S> {
    /// Shell runtime the bootstrap initializes.
    pub shell: &'a mut S,
    /// Metrics updated by lifecycle terminal writes.
    pub metrics: &'a mut Metrics,
    /// Footer rows reserved below the transcript band.
    pub footer_rows: u16,
    /// Minimum body rows to reserve at startup.
    pub startup_min_body_rows: u16,
    /// Default model id when settings do not override it.
    pub default_model: &'a str,
    /// Default agent step limit when settings do not override it.
    pub default_agent_step_limit: usize,
    /// Secret store used to load catalog startup state.
    pub secret_store: Arc<dyn SecretStore>,
    /// Whether startup recording was requested.
    pub record_requested: bool,
    /// Version string recorded with a session tape, when recording.
    pub trogonai_version: &'a str,
}

/// Why an alternate-screen transition could not proceed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AlternateScreenError {
    /// Another screen already owns the alternate buffer.
    #[error("AlternateScreenAlreadyOwned")]
    AlternateScreenAlreadyOwned,
    /// The approval screen is not active.
    #[error("ApprovalScreenNotActive")]
    ApprovalScreenNotActive,
    /// The catalog menu screen is not active.
    #[error("CatalogMenuScreenNotActive")]
    CatalogMenuScreenNotActive,
    /// The terminal session screen is not active.
    #[error("TerminalSessionScreenNotActive")]
    TerminalSessionScreenNotActive,
    /// A terminal transition could not be written.
    #[error(transparent)]
    TerminalOutput(#[from] TerminalOutputError),
}

/// Whether full transcript is active in any lifecycle form.
#[must_use]
pub fn full_transcript_active(terminal: &InteractiveTerminalState, shell: &dyn LifecycleShellHost) -> bool {
    full_transcript_state_is_active(full_transcript_lifecycle_state(terminal, shell))
}

fn set_full_transcript_projection<S: LifecycleShellHost>(
    shell: &mut S,
    depth: TranscriptDepth,
) -> Result<(), TerminalOutputError> {
    shell.set_transcript_presentation_depth(depth)
}

fn enter_full_transcript_screen<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<(), AlternateScreenError> {
    enter_alternate_screen(terminal, shell, metrics, AlternateScreenOwner::FullTranscript)
}

fn set_full_transcript_screen_mouse_tracking<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
    enabled: bool,
) -> Result<(), TerminalOutputError> {
    set_alternate_screen_mouse_tracking(terminal, shell, metrics, AlternateScreenOwner::FullTranscript, enabled)
}

/// Opens the full-transcript alternate screen and projection together.
pub fn open_full_transcript<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<(), AlternateScreenError> {
    if terminal.alternate_screen_owner != AlternateScreenOwner::None && !terminal.full_transcript_screen_active() {
        return Err(AlternateScreenError::AlternateScreenAlreadyOwned);
    }

    set_full_transcript_projection(shell, TranscriptDepth::Full)?;

    if let Err(error) = enter_full_transcript_screen(terminal, shell, metrics) {
        let _ = set_full_transcript_projection(shell, TranscriptDepth::Inline);
        return Err(error);
    }

    if let Err(error) = set_full_transcript_screen_mouse_tracking(terminal, shell, metrics, true) {
        let _ = leave_full_transcript_screen(terminal, shell, metrics);
        let _ = set_full_transcript_projection(shell, TranscriptDepth::Inline);
        return Err(error.into());
    }
    Ok(())
}

/// Closes full transcript and restores the primary transcript band.
pub fn close_full_transcript<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<(), TerminalOutputError> {
    let primary_restore = shell.full_transcript_primary_restore();
    if terminal.full_transcript_screen_active() {
        leave_full_transcript_screen(terminal, shell, metrics)?;
    }
    set_full_transcript_projection(shell, TranscriptDepth::Inline)?;
    match primary_restore {
        FullTranscriptPrimaryRestore::Changed => {}
        FullTranscriptPrimaryRestore::Exact => shell.retain_restored_primary_transcript(),
        // A resize while the alternate buffer was up left its reset debt in
        // place, and the next inline frame settles it with a full clear and
        // replay, as for a resize seen inline. Settling it here instead would
        // let that frame diff against rows the replay has already moved.
        FullTranscriptPrimaryRestore::Resized | FullTranscriptPrimaryRestore::ChangedResized => {}
    }
    Ok(())
}

/// Reconciles terminal/projection drift back to inline before rendering.
pub fn recover_full_transcript_drift_before_render<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<bool, TerminalOutputError> {
    let state = full_transcript_lifecycle_state(terminal, shell);
    if !full_transcript_state_drifted(state) {
        return Ok(false);
    }
    close_full_transcript(terminal, shell, metrics)?;
    Ok(true)
}

/// Installs abnormal-exit handlers when the platform supports them.
pub fn install_abnormal_exit_handlers(handlers: &mut dyn AbnormalExitHandlers, tmux: Option<&str>) {
    if !supports_terminal_job_control(Target::current()) {
        return;
    }
    let restore = abnormal_exit_restore_sequence(tmux);
    let _ = handlers.install(restore);
}

/// Removes abnormal-exit handlers when the platform supports them.
pub fn uninstall_abnormal_exit_handlers(handlers: &mut dyn AbnormalExitHandlers) {
    if !supports_terminal_job_control(Target::current()) {
        return;
    }
    let _ = handlers.uninstall();
}

/// Leaves interactive mode and resumes the cursor below the committed frame.
pub fn finish_leaving_interactive_mode<S: LifecycleShellHost>(
    shell: &mut S,
    metrics: &mut Metrics,
    raw_mode: &mut Option<Box<dyn RawTerminalMode>>,
) {
    let _ = shell.erase_current_footer_frame(metrics);
    if let Some(raw) = raw_mode.as_mut() {
        let _ = raw.restore();
    }
    emit_shutdown_cleanup_and_resume(shell, metrics);
}

/// Restores cooked terminal mode for Ctrl-Z / SIGTSTP without ending the session.
pub fn suspend_terminal_for_job_control<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
    raw_mode: &mut Option<Box<dyn RawTerminalMode>>,
    tmux: Option<&str>,
) {
    leave_alternate_screens(terminal, shell, metrics);
    let _ = shell.write_lifecycle_terminal_bytes(metrics, normal_exit_restore_sequence(tmux).as_bytes());
    finish_leaving_interactive_mode(shell, metrics, raw_mode);
}

/// Raises SIGTSTP after restoring cooked mode, then rebuilds interactive state.
#[allow(clippy::too_many_arguments)]
pub fn suspend_to_job_control<S, T>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
    raw_mode: &mut Option<Box<dyn RawTerminalMode>>,
    job_control: &dyn JobControl,
    bootstrap_terminal: &mut T,
    footer_rows: u16,
    tmux: Option<&str>,
) -> Result<(), TerminalOutputError>
where
    S: LifecycleShellHost,
    T: bootstrap::LifecycleBootstrapTerminal,
{
    if !job_control.supports_job_control() {
        return Ok(());
    }

    suspend_terminal_for_job_control(terminal, shell, metrics, raw_mode, tmux);
    job_control
        .suspend()
        .map_err(|error| TerminalOutputError::Failed(error.to_string()))?;
    resume_terminal_after_job_control(bootstrap_terminal, shell, metrics, raw_mode, footer_rows, tmux)
}

/// Re-arms raw mode and requests a full repaint after job-control continue.
pub fn resume_terminal_after_job_control<T, S>(
    terminal: &mut T,
    shell: &mut S,
    metrics: &mut Metrics,
    raw_mode: &mut Option<Box<dyn RawTerminalMode>>,
    footer_rows: u16,
    tmux: Option<&str>,
) -> Result<(), TerminalOutputError>
where
    T: bootstrap::LifecycleBootstrapTerminal,
    S: LifecycleShellHost,
{
    let layout = terminal.query_layout(footer_rows).unwrap_or_else(|_| shell.layout());
    shell.set_layout(layout);
    if raw_mode.is_none() {
        return Ok(());
    }
    if let Some(raw) = raw_mode.as_mut() {
        raw.reapply()
            .map_err(|error| TerminalOutputError::Failed(error.to_string()))?;
    }
    enable_interactive_terminal_modes(shell, metrics, tmux)?;
    shell.request_terminal_reset(metrics)?;
    shell.request_first_frame_render();
    Ok(())
}

/// Shuts down an interactive shell session and restores the terminal.
#[allow(clippy::too_many_arguments)]
pub fn shutdown_interactive_shell<S>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
    raw_mode: &mut Option<Box<dyn RawTerminalMode>>,
    resize_watch: &mut Option<Box<dyn TerminalResizes>>,
    abnormal_exit: &mut dyn AbnormalExitHandlers,
    title: &dyn TerminalTitle,
    recording: &mut dyn bootstrap::LifecycleRecording,
    tmux: Option<&str>,
) where
    S: LifecycleShellHost,
{
    leave_alternate_screens(terminal, shell, metrics);
    *resize_watch = None;
    uninstall_abnormal_exit_handlers(abnormal_exit);
    let _ = shell.write_lifecycle_terminal_bytes(metrics, normal_exit_restore_sequence(tmux).as_bytes());
    title.clear();
    recording.shutdown();
    finish_leaving_interactive_mode(shell, metrics, raw_mode);
}

/// Shell-side hooks for lifecycle terminal writes and transcript depth.
pub trait LifecycleShellHost {
    /// Writes lifecycle bytes to the terminal and shadow grid.
    fn write_lifecycle_terminal_bytes(
        &mut self,
        metrics: &mut Metrics,
        bytes: &[u8],
    ) -> Result<(), TerminalOutputError>;

    /// Current terminal layout.
    fn layout(&self) -> Layout;

    /// Replaces the shell layout after a terminal query.
    fn set_layout(&mut self, layout: Layout);

    /// Cursor row used when no footer frame has committed yet.
    fn cursor_row(&self) -> u16;

    /// Whether synchronized updates are enabled for this shell.
    fn sync_updates_enabled(&self) -> bool;

    /// Whether the footer viewport has committed a frame.
    fn footer_has_frame(&self) -> bool;

    /// Top row of the committed footer frame geometry.
    fn footer_geometry_top(&self) -> u16;

    /// Whether the full-transcript projection is active.
    fn full_transcript_active(&self) -> bool;

    /// Sets transcript presentation depth.
    fn set_transcript_presentation_depth(&mut self, depth: TranscriptDepth) -> Result<(), TerminalOutputError>;

    /// Current transcript presentation depth.
    fn transcript_presentation_depth(&self) -> TranscriptDepth;

    /// Primary-band restore classification when closing full transcript.
    fn full_transcript_primary_restore(&self) -> FullTranscriptPrimaryRestore {
        FullTranscriptPrimaryRestore::Changed
    }

    /// Retains the primary transcript band unchanged after close.
    fn retain_restored_primary_transcript(&mut self) {}

    /// Erases the committed footer frame during shutdown cleanup.
    fn erase_current_footer_frame(&mut self, _metrics: &mut Metrics) -> Result<(), TerminalOutputError> {
        Ok(())
    }

    /// Rebuilds terminal state after job-control continue.
    fn request_terminal_reset(&mut self, _metrics: &mut Metrics) -> Result<(), TerminalOutputError> {
        Ok(())
    }

    /// Requests a full first-frame repaint after job-control continue.
    fn request_first_frame_render(&mut self) {}
}

/// Whether credential onboarding should be skipped at startup.
#[must_use]
pub fn credential_onboarding_disabled(environment: &dyn Environment) -> bool {
    let Some(value) = environment.var("TROGONAI_AGENT_SKIP_ONBOARDING") else {
        return false;
    };
    let trimmed = value.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if trimmed.is_empty() {
        return false;
    }
    trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
}

/// Row from which shutdown cleanup should erase to the bottom of the screen.
#[must_use]
pub fn shutdown_cleanup_row(shell: &dyn LifecycleShellHost) -> u16 {
    let row = if shell.footer_has_frame() {
        shell.footer_geometry_top()
    } else {
        shell.cursor_row()
    };
    if row == 0 {
        return 1;
    }
    let rows = shell.layout().rows();
    if rows == 0 {
        return row;
    }
    row.min(rows)
}

/// Classifies full-transcript lifecycle across terminal and projection.
#[must_use]
pub fn full_transcript_lifecycle_state(
    terminal: &InteractiveTerminalState,
    shell: &dyn LifecycleShellHost,
) -> FullTranscriptLifecycleState {
    let terminal_active = terminal.full_transcript_screen_active();
    let projection_active = shell.full_transcript_active();
    match (terminal_active, projection_active) {
        (true, true) => FullTranscriptLifecycleState::Active,
        (true, false) => FullTranscriptLifecycleState::TerminalOnly,
        (false, true) => FullTranscriptLifecycleState::ProjectionOnly,
        (false, false) => FullTranscriptLifecycleState::Inactive,
    }
}

/// Whether a full-transcript lifecycle state is active in any form.
#[must_use]
pub const fn full_transcript_state_is_active(state: FullTranscriptLifecycleState) -> bool {
    !matches!(state, FullTranscriptLifecycleState::Inactive)
}

/// Whether terminal ownership and projection have drifted apart.
#[must_use]
pub const fn full_transcript_state_drifted(state: FullTranscriptLifecycleState) -> bool {
    matches!(
        state,
        FullTranscriptLifecycleState::TerminalOnly | FullTranscriptLifecycleState::ProjectionOnly
    )
}

/// Frame transition for restoring approval inline without leaving ownership
/// armed until commit.
#[must_use]
pub fn approval_inline_restore_transition(terminal: &InteractiveTerminalState) -> ApprovalInlineRestoreTransition {
    if !terminal.file_approval_screen_active() {
        return ApprovalInlineRestoreTransition::None;
    }
    ApprovalInlineRestoreTransition::RestoreNormalScreen {
        mouse_tracking_active: terminal.alternate_mouse_tracking_active,
    }
}

/// Clears approval alternate-screen ownership after an inline restore commit.
pub fn commit_approval_inline_restore(terminal: &mut InteractiveTerminalState) {
    if !terminal.file_approval_screen_active() {
        return;
    }
    terminal.alternate_mouse_tracking_active = false;
    terminal.alternate_screen_owner = AlternateScreenOwner::None;
    terminal.alternate_frame_layout_id = 0;
}

/// Enables keyboard and paste protocol modes for an interactive session.
pub fn enable_interactive_terminal_modes<S: LifecycleShellHost>(
    shell: &mut S,
    metrics: &mut Metrics,
    tmux: Option<&str>,
) -> Result<(), TerminalOutputError> {
    shell.write_lifecycle_terminal_bytes(metrics, interactive_mode_enable_sequence(tmux).as_bytes())
}

/// Emits shutdown cleanup and resumes the cursor below the committed frame.
pub fn emit_shutdown_cleanup_and_resume<S: LifecycleShellHost>(shell: &mut S, metrics: &mut Metrics) {
    if shell.sync_updates_enabled() {
        let _ = shell.write_lifecycle_terminal_bytes(metrics, b"\x1b[?2026l");
    }
    let _ = shell.write_lifecycle_terminal_bytes(metrics, b"\x1b[?7h\x1b[0m");
    let cursor = move_cursor_sequence(shutdown_cleanup_row(shell), 1);
    let _ = shell.write_lifecycle_terminal_bytes(metrics, cursor.as_bytes());
    let _ = shell.write_lifecycle_terminal_bytes(metrics, b"\x1b[J\x1b[?25h\n");
}

/// Pushes launch rows into scrollback by emitting newlines from the bottom row.
pub fn push_launch_rows_into_scrollback<S: LifecycleShellHost>(
    shell: &mut S,
    metrics: &mut Metrics,
    rows: u16,
) -> Result<(), TerminalOutputError> {
    if rows == 0 || shell.layout().rows() == 0 {
        return Ok(());
    }
    let cursor = move_cursor_sequence(shell.layout().rows(), 1);
    shell.write_lifecycle_terminal_bytes(metrics, cursor.as_bytes())?;
    let mut remaining = rows;
    let chunk = [b'\n'; 64];
    while remaining > 0 {
        let count = remaining.min(chunk.len() as u16);
        shell.write_lifecycle_terminal_bytes(metrics, &chunk[..count as usize])?;
        remaining -= count;
    }
    Ok(())
}

/// Prepares the startup viewport row and optional scrollback push.
pub fn prepare_startup_viewport<S: LifecycleShellHost>(
    shell: &mut S,
    metrics: &mut Metrics,
    launch_start_row: &mut u16,
    startup_min_body_rows: u16,
    startup_scrollback: bool,
) -> Result<u16, TerminalOutputError> {
    if startup_scrollback && *launch_start_row > 1 {
        push_launch_rows_into_scrollback(shell, metrics, *launch_start_row - 1)?;
        *launch_start_row = 1;
    } else if shell.layout().content_bottom() > 0 {
        let reserve_rows = startup_min_body_rows.min(shell.layout().content_bottom());
        let max_start_row = if reserve_rows > 0 {
            shell.layout().content_bottom() - reserve_rows + 1
        } else {
            shell.layout().content_bottom()
        };
        if *launch_start_row > max_start_row {
            push_launch_rows_into_scrollback(shell, metrics, *launch_start_row - max_start_row)?;
            *launch_start_row = max_start_row;
        }
    }
    Ok(startup_min_body_rows)
}

fn enter_alternate_screen<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
    owner: AlternateScreenOwner,
) -> Result<(), AlternateScreenError> {
    if terminal.alternate_screen_owner == owner {
        return Ok(());
    }
    if terminal.alternate_screen_owner != AlternateScreenOwner::None {
        return Err(AlternateScreenError::AlternateScreenAlreadyOwned);
    }
    terminal.alternate_screen_owner = owner;
    terminal.alternate_frame_layout_id = 0;
    shell
        .write_lifecycle_terminal_bytes(metrics, ALTERNATE_SCREEN_ENTER_SEQUENCE.as_bytes())
        .map_err(AlternateScreenError::TerminalOutput)
}

fn leave_alternate_screen<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
    owner: AlternateScreenOwner,
) -> Result<(), TerminalOutputError> {
    if terminal.alternate_screen_owner != owner {
        return Ok(());
    }
    let restore = alternate_screen_leave_sequence(terminal.alternate_mouse_tracking_active).as_bytes();
    shell.write_lifecycle_terminal_bytes(metrics, restore)?;
    terminal.alternate_mouse_tracking_active = false;
    terminal.alternate_screen_owner = AlternateScreenOwner::None;
    terminal.alternate_frame_layout_id = 0;
    Ok(())
}

fn set_alternate_screen_mouse_tracking<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
    owner: AlternateScreenOwner,
    enabled: bool,
) -> Result<(), TerminalOutputError> {
    if terminal.alternate_screen_owner != owner || terminal.alternate_mouse_tracking_active == enabled {
        return Ok(());
    }
    if enabled {
        terminal.alternate_mouse_tracking_active = true;
        shell.write_lifecycle_terminal_bytes(metrics, ALTERNATE_MOUSE_TRACKING_ENTER_SEQUENCE.as_bytes())
    } else {
        shell.write_lifecycle_terminal_bytes(metrics, ALTERNATE_MOUSE_TRACKING_LEAVE_SEQUENCE.as_bytes())?;
        terminal.alternate_mouse_tracking_active = false;
        Ok(())
    }
}

/// Leaves whichever alternate screen is currently active.
pub fn leave_alternate_screens<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) {
    let owner = terminal.alternate_screen_owner;
    let result = match owner {
        AlternateScreenOwner::None => Ok(()),
        AlternateScreenOwner::FileApproval => leave_approval_screen(terminal, shell, metrics),
        AlternateScreenOwner::FullTranscript => leave_full_transcript_screen(terminal, shell, metrics),
        AlternateScreenOwner::CatalogMenu => leave_catalog_menu_screen(terminal, shell, metrics),
        AlternateScreenOwner::SubagentManager => leave_subagent_manager_screen(terminal, shell, metrics),
        AlternateScreenOwner::TerminalSession => leave_terminal_session_screen(terminal, shell, metrics, None),
    };
    let _ = result;
}

/// Enters the file-approval alternate screen.
pub fn enter_approval_screen<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<(), AlternateScreenError> {
    enter_alternate_screen(terminal, shell, metrics, AlternateScreenOwner::FileApproval)
}

/// Leaves the file-approval alternate screen.
pub fn leave_approval_screen<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<(), TerminalOutputError> {
    leave_alternate_screen(terminal, shell, metrics, AlternateScreenOwner::FileApproval)
}

/// Sets mouse tracking for the approval alternate screen.
pub fn set_approval_screen_mouse_tracking<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
    enabled: bool,
) -> Result<(), TerminalOutputError> {
    set_alternate_screen_mouse_tracking(terminal, shell, metrics, AlternateScreenOwner::FileApproval, enabled)
}

/// Leaves the catalog menu alternate screen.
pub fn leave_catalog_menu_screen<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<(), TerminalOutputError> {
    leave_alternate_screen(terminal, shell, metrics, AlternateScreenOwner::CatalogMenu)
}

/// Transfers catalog-menu alternate-screen ownership to the subagent manager.
pub fn handoff_catalog_menu_to_subagent_manager(
    terminal: &mut InteractiveTerminalState,
) -> Result<(), AlternateScreenError> {
    if !terminal.catalog_menu_screen_active() {
        return Err(AlternateScreenError::CatalogMenuScreenNotActive);
    }
    terminal.alternate_screen_owner = AlternateScreenOwner::SubagentManager;
    terminal.alternate_frame_layout_id = 0;
    Ok(())
}

/// Transfers approval alternate-screen ownership to the subagent manager.
pub fn handoff_approval_to_subagent_manager<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<(), AlternateScreenError> {
    if !terminal.file_approval_screen_active() {
        return Err(AlternateScreenError::ApprovalScreenNotActive);
    }
    set_alternate_screen_mouse_tracking(terminal, shell, metrics, AlternateScreenOwner::FileApproval, false)
        .map_err(AlternateScreenError::TerminalOutput)?;
    terminal.alternate_screen_owner = AlternateScreenOwner::SubagentManager;
    terminal.alternate_frame_layout_id = 0;
    Ok(())
}

/// Enters the subagent manager alternate screen.
pub fn enter_subagent_manager_screen<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<(), AlternateScreenError> {
    enter_alternate_screen(terminal, shell, metrics, AlternateScreenOwner::SubagentManager)
}

/// Leaves the subagent manager alternate screen.
pub fn leave_subagent_manager_screen<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<(), TerminalOutputError> {
    leave_alternate_screen(terminal, shell, metrics, AlternateScreenOwner::SubagentManager)
}

/// Enters the terminal-session alternate screen with a cleared buffer.
pub fn enter_terminal_session_screen<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<(), AlternateScreenError> {
    enter_alternate_screen(terminal, shell, metrics, AlternateScreenOwner::TerminalSession)?;
    shell
        .write_lifecycle_terminal_bytes(
            metrics,
            format!("{TERMINAL_TAKEOVER_RESET_SEQUENCE}\x1b[2J\x1b[H").as_bytes(),
        )
        .map_err(AlternateScreenError::TerminalOutput)
}

/// Leaves the terminal-session alternate screen and restores interactive modes.
pub fn leave_terminal_session_screen<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
    tmux: Option<&str>,
) -> Result<(), TerminalOutputError> {
    if !terminal.terminal_session_screen_active() {
        return Ok(());
    }
    let restore = format!(
        "{}{}",
        TERMINAL_TAKEOVER_RESET_SEQUENCE,
        alternate_screen_leave_sequence(false)
    );
    shell.write_lifecycle_terminal_bytes(metrics, restore.as_bytes())?;
    enable_interactive_terminal_modes(shell, metrics, tmux)?;
    terminal.alternate_mouse_tracking_active = false;
    terminal.alternate_screen_owner = AlternateScreenOwner::None;
    terminal.alternate_frame_layout_id = 0;
    Ok(())
}

/// Transfers terminal-session alternate-screen ownership to the subagent manager.
pub fn handoff_terminal_session_to_subagent_manager<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
    tmux: Option<&str>,
) -> Result<(), AlternateScreenError> {
    if !terminal.terminal_session_screen_active() {
        return Err(AlternateScreenError::TerminalSessionScreenNotActive);
    }
    shell
        .write_lifecycle_terminal_bytes(
            metrics,
            format!("{TERMINAL_TAKEOVER_RESET_SEQUENCE}\x1b[2J\x1b[H").as_bytes(),
        )
        .map_err(AlternateScreenError::TerminalOutput)?;
    enable_interactive_terminal_modes(shell, metrics, tmux).map_err(AlternateScreenError::TerminalOutput)?;
    terminal.alternate_mouse_tracking_active = false;
    terminal.alternate_screen_owner = AlternateScreenOwner::SubagentManager;
    terminal.alternate_frame_layout_id = 0;
    Ok(())
}

fn leave_full_transcript_screen<S: LifecycleShellHost>(
    terminal: &mut InteractiveTerminalState,
    shell: &mut S,
    metrics: &mut Metrics,
) -> Result<(), TerminalOutputError> {
    leave_alternate_screen(terminal, shell, metrics, AlternateScreenOwner::FullTranscript)
}

/// Writes lifecycle terminal bytes through the shell host seam.
pub fn write_lifecycle_terminal_bytes_for<S: LifecycleShellHost>(
    shell: &mut S,
    metrics: &mut Metrics,
    bytes: &[u8],
) -> Result<(), TerminalOutputError> {
    shell.write_lifecycle_terminal_bytes(metrics, bytes)
}

#[cfg(test)]
mod tests;
