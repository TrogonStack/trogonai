use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::terminal_output::CapturingTerminalOutput;
use trogonai_harness_output::Depth as TranscriptDepth;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_types::Layout;

use super::*;

fn layout(rows: u16, cols: u16) -> Layout {
    Layout::from_geometry(rows, cols, rows.saturating_sub(4), rows - 3, rows - 2, rows - 1, rows)
}

struct TestShell {
    output: CapturingTerminalOutput,
    recording: Recording,
    shadow: Option<Grid>,
    shell_layout: Layout,
    cursor_row: u16,
    sync_updates_enabled: bool,
    footer_has_frame: bool,
    footer_geometry_top: u16,
    full_transcript_active: bool,
    transcript_depth: TranscriptDepth,
    fail_writes: bool,
}

#[derive(Default)]
struct Recording {
    bytes: Vec<u8>,
}

impl LifecycleFrameRecorder for Recording {
    fn record_stdout(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }
}

impl TestShell {
    fn new(rows: u16, cols: u16) -> Self {
        Self {
            output: CapturingTerminalOutput::new(),
            recording: Recording::default(),
            shadow: None,
            shell_layout: layout(rows, cols),
            cursor_row: 1,
            sync_updates_enabled: false,
            footer_has_frame: false,
            footer_geometry_top: 0,
            full_transcript_active: false,
            transcript_depth: TranscriptDepth::Inline,
            fail_writes: false,
        }
    }

    fn enable_shadow(&mut self) {
        enable_shadow_vt(&mut self.shadow, self.shell_layout).expect("valid shadow");
    }
}

impl LifecycleShellHost for TestShell {
    fn write_lifecycle_terminal_bytes(
        &mut self,
        metrics: &mut Metrics,
        bytes: &[u8],
    ) -> Result<(), TerminalOutputError> {
        if self.fail_writes {
            return Err(TerminalOutputError::Unsupported);
        }
        write_lifecycle_terminal_bytes(&self.output, &mut self.recording, &mut self.shadow, metrics, bytes)
    }

    fn layout(&self) -> Layout {
        self.shell_layout
    }

    fn set_layout(&mut self, layout: Layout) {
        self.shell_layout = layout;
    }

    fn cursor_row(&self) -> u16 {
        self.cursor_row
    }

    fn sync_updates_enabled(&self) -> bool {
        self.sync_updates_enabled
    }

    fn footer_has_frame(&self) -> bool {
        self.footer_has_frame
    }

    fn footer_geometry_top(&self) -> u16 {
        self.footer_geometry_top
    }

    fn full_transcript_active(&self) -> bool {
        self.full_transcript_active
    }

    fn set_transcript_presentation_depth(&mut self, depth: TranscriptDepth) -> Result<(), TerminalOutputError> {
        self.transcript_depth = depth;
        self.full_transcript_active = !matches!(depth, TranscriptDepth::Inline);
        Ok(())
    }

    fn transcript_presentation_depth(&self) -> TranscriptDepth {
        self.transcript_depth
    }
}

#[test]
fn credential_onboarding_is_skipped_for_truthy_env_values() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_SKIP_ONBOARDING", "1");
    assert!(credential_onboarding_disabled(&environment));
}

#[test]
fn credential_onboarding_is_not_skipped_for_zero_or_false() {
    for value in ["0", "false", "FALSE"] {
        let environment = MapEnvironment::new().with("TROGONAI_AGENT_SKIP_ONBOARDING", value);
        assert!(!credential_onboarding_disabled(&environment));
    }
}

#[test]
fn approval_alternate_screen_lifecycle_restores_the_shadow_terminal_once() {
    let mut shell = TestShell::new(4, 16);
    shell.enable_shadow();
    let mut metrics = Metrics::default();
    let mut terminal = InteractiveTerminalState::default();

    write_lifecycle_terminal_bytes_for(&mut shell, &mut metrics, b"normal").expect("writes");
    enter_approval_screen(&mut terminal, &mut shell, &mut metrics).expect("enters");
    enter_approval_screen(&mut terminal, &mut shell, &mut metrics).expect("idempotent");
    set_approval_screen_mouse_tracking(&mut terminal, &mut shell, &mut metrics, true).expect("enables");
    set_approval_screen_mouse_tracking(&mut terminal, &mut shell, &mut metrics, true).expect("idempotent");
    write_lifecycle_terminal_bytes_for(&mut shell, &mut metrics, b"approval").expect("writes");
    leave_approval_screen(&mut terminal, &mut shell, &mut metrics).expect("leaves");
    leave_approval_screen(&mut terminal, &mut shell, &mut metrics).expect("idempotent");

    let bytes = shell.output.written_text().expect("lifecycle bytes are utf-8");
    assert_eq!(bytes.matches("\x1b[?1049h").count(), 1);
    assert_eq!(bytes.matches("\x1b[?1049l").count(), 1);
    assert_eq!(bytes.matches("\x1b[?1000h").count(), 1);
    assert_eq!(bytes.matches("\x1b[?1006h").count(), 1);
    assert_eq!(bytes.matches("\x1b[?1000l").count(), 1);
    assert_eq!(bytes.matches("\x1b[?1006l").count(), 1);
    assert!(!terminal.file_approval_screen_active());
    assert!(!terminal.alternate_mouse_tracking_active);
    assert_eq!(
        shell
            .shadow
            .as_mut()
            .expect("shadow")
            .cell_at(1, 1)
            .expect("cell")
            .codepoint,
        'n'
    );
}

#[test]
fn approval_inline_restore_keeps_ownership_armed_until_frame_commit() {
    let mut terminal = InteractiveTerminalState {
        alternate_screen_owner: AlternateScreenOwner::FileApproval,
        alternate_mouse_tracking_active: true,
        alternate_frame_layout_id: 51,
    };

    match approval_inline_restore_transition(&terminal) {
        ApprovalInlineRestoreTransition::RestoreNormalScreen { mouse_tracking_active } => {
            assert!(mouse_tracking_active)
        }
        ApprovalInlineRestoreTransition::None => panic!("expected restore"),
    }
    assert!(terminal.file_approval_screen_active());
    assert!(terminal.alternate_mouse_tracking_active);
    assert_eq!(terminal.alternate_frame_layout_id, 51);

    commit_approval_inline_restore(&mut terminal);
    assert!(!terminal.file_approval_screen_active());
    assert!(!terminal.alternate_mouse_tracking_active);
    assert_eq!(terminal.alternate_frame_layout_id, 0);
    assert_eq!(
        approval_inline_restore_transition(&terminal),
        ApprovalInlineRestoreTransition::None
    );
}

#[test]
fn approval_hands_its_alternate_screen_to_subagent_manager_without_buffer_swap() {
    let mut shell = TestShell::new(24, 80);
    let mut metrics = Metrics::default();
    let mut terminal = InteractiveTerminalState::default();
    assert_eq!(
        handoff_approval_to_subagent_manager(&mut terminal, &mut shell, &mut metrics),
        Err(AlternateScreenError::ApprovalScreenNotActive)
    );

    terminal.alternate_screen_owner = AlternateScreenOwner::FileApproval;
    terminal.alternate_mouse_tracking_active = true;
    terminal.alternate_frame_layout_id = 52;
    handoff_approval_to_subagent_manager(&mut terminal, &mut shell, &mut metrics).expect("hands off");
    assert_eq!(
        shell.output.written(),
        ALTERNATE_MOUSE_TRACKING_LEAVE_SEQUENCE.as_bytes()
    );
    assert!(!shell.output.written_text().expect("utf-8").contains("\x1b[?1049l"));
    assert!(terminal.subagent_manager_screen_active());
    assert!(!terminal.alternate_mouse_tracking_active);
    assert_eq!(terminal.alternate_frame_layout_id, 0);
}

#[test]
fn launch_scrollback_push_creates_top_of_viewport_space() {
    let mut shell = TestShell::new(24, 80);
    let mut metrics = Metrics::default();
    push_launch_rows_into_scrollback(&mut shell, &mut metrics, 3).expect("pushes");
    assert_eq!(shell.output.written(), b"\x1b[24;1H\n\n\n");
}

#[test]
fn prepare_startup_viewport_uses_scrollback_setting_for_launch_push_only() {
    let mut metrics = Metrics::default();

    let mut enabled_shell = TestShell::new(24, 80);
    let mut enabled_launch_row = 6;
    let enabled_reservation =
        prepare_startup_viewport(&mut enabled_shell, &mut metrics, &mut enabled_launch_row, 11, true)
            .expect("prepares");
    assert_eq!(enabled_launch_row, 1);
    assert_eq!(enabled_reservation, 11);
    assert_eq!(enabled_shell.output.written(), b"\x1b[24;1H\n\n\n\n\n");

    let mut disabled_shell = TestShell::new(24, 80);
    let mut disabled_launch_row = 6;
    let disabled_reservation =
        prepare_startup_viewport(&mut disabled_shell, &mut metrics, &mut disabled_launch_row, 11, false)
            .expect("prepares");
    assert_eq!(disabled_launch_row, 6);
    assert_eq!(disabled_reservation, 11);
    assert!(disabled_shell.output.written().is_empty());
}

#[test]
fn shutdown_cleanup_erases_from_footer_frame_top_after_frame_commit() {
    let mut shell = TestShell::new(24, 80);
    shell.cursor_row = 6;
    shell.footer_has_frame = true;
    shell.footer_geometry_top = 21;
    let mut metrics = Metrics::default();
    emit_shutdown_cleanup_and_resume(&mut shell, &mut metrics);
    let bytes = shell.output.written_text().expect("lifecycle bytes are utf-8");
    assert!(!bytes.contains("\x1b[6;1H\x1b[J"));
    assert!(bytes.contains("\x1b[21;1H\x1b[J"));
}

#[test]
fn closed_catalog_hands_its_alternate_screen_directly_to_subagent_manager() {
    let mut terminal = InteractiveTerminalState::default();
    assert_eq!(
        handoff_catalog_menu_to_subagent_manager(&mut terminal),
        Err(AlternateScreenError::CatalogMenuScreenNotActive)
    );
    terminal.alternate_screen_owner = AlternateScreenOwner::CatalogMenu;
    terminal.alternate_frame_layout_id = 73;
    handoff_catalog_menu_to_subagent_manager(&mut terminal).expect("hands off");
    assert!(terminal.subagent_manager_screen_active());
    assert_eq!(terminal.alternate_frame_layout_id, 0);
}

#[test]
fn full_transcript_drift_recovery_closes_a_terminal_only_screen() {
    let mut shell = TestShell::new(4, 16);
    let mut metrics = Metrics::default();
    let mut terminal = InteractiveTerminalState {
        alternate_screen_owner: AlternateScreenOwner::FullTranscript,
        ..InteractiveTerminalState::default()
    };
    assert!(recover_full_transcript_drift_before_render(&mut terminal, &mut shell, &mut metrics).expect("recovers"));
    assert!(!terminal.full_transcript_screen_active());
    assert!(!shell.full_transcript_active);
}

#[test]
fn full_transcript_drift_recovery_closes_a_projection_only_state_without_leaving_alternate_screen() {
    let mut shell = TestShell::new(4, 16);
    shell.full_transcript_active = true;
    let mut metrics = Metrics::default();
    let mut terminal = InteractiveTerminalState::default();
    assert!(recover_full_transcript_drift_before_render(&mut terminal, &mut shell, &mut metrics).expect("recovers"));
    assert!(!shell.full_transcript_active);
    assert!(shell.output.written().is_empty());
}

#[test]
fn abnormal_exit_restoration_leaves_the_alternate_screen_before_the_newline() {
    assert!(ABNORMAL_EXIT_RESTORE_SEQUENCE.starts_with("\x1b[?2026l"));
    let leave = alternate_screen_leave_sequence(false);
    assert!(
        ABNORMAL_EXIT_RESTORE_SEQUENCE.find("\x1b[?2026l").expect("sync off")
            < ABNORMAL_EXIT_RESTORE_SEQUENCE.find(leave).expect("alternate leave")
    );
}

#[test]
fn terminal_keyboard_restore_stays_paired_with_enable_policy() {
    assert!(normal_exit_restore_sequence(None).contains("\x1b[<u"));
    assert!(ABNORMAL_EXIT_RESTORE_SEQUENCE.contains("\x1b[<u"));

    let tmux_restore = normal_exit_restore_sequence(Some(""));
    assert!(!tmux_restore.contains("\x1b[<u"));
    assert!(!TMUX_ABNORMAL_EXIT_RESTORE_SEQUENCE.contains("\x1b[<u"));
    assert!(tmux_restore.contains("\x1b[?2004l"));
    assert!(tmux_restore.contains("\x1b[>4;0m"));
}

#[test]
fn full_transcript_lifecycle_owns_terminal_and_projection_together() {
    let mut shell = TestShell::new(4, 16);
    let mut metrics = Metrics::default();
    let mut terminal = InteractiveTerminalState::default();

    open_full_transcript(&mut terminal, &mut shell, &mut metrics).expect("opens");
    open_full_transcript(&mut terminal, &mut shell, &mut metrics).expect("idempotent");
    assert_eq!(
        full_transcript_lifecycle_state(&terminal, &shell),
        FullTranscriptLifecycleState::Active
    );
    assert!(terminal.alternate_mouse_tracking_active);

    close_full_transcript(&mut terminal, &mut shell, &mut metrics).expect("closes");
    close_full_transcript(&mut terminal, &mut shell, &mut metrics).expect("idempotent");
    assert_eq!(
        full_transcript_lifecycle_state(&terminal, &shell),
        FullTranscriptLifecycleState::Inactive
    );
    assert!(!terminal.alternate_mouse_tracking_active);

    let bytes = shell.output.written_text().expect("utf-8");
    assert_eq!(bytes.matches(ALTERNATE_SCREEN_ENTER_SEQUENCE).count(), 1);
    assert_eq!(bytes.matches("\x1b[?1049l").count(), 1);
}

#[test]
fn terminal_takeover_hands_the_alternate_buffer_back_once() {
    let mut shell = TestShell::new(24, 80);
    let mut metrics = Metrics::default();
    let mut terminal = InteractiveTerminalState::default();

    enter_subagent_manager_screen(&mut terminal, &mut shell, &mut metrics).expect("manager");
    leave_subagent_manager_screen(&mut terminal, &mut shell, &mut metrics).expect("leave manager");
    enter_terminal_session_screen(&mut terminal, &mut shell, &mut metrics).expect("terminal");
    handoff_terminal_session_to_subagent_manager(&mut terminal, &mut shell, &mut metrics, None).expect("handoff");
    leave_subagent_manager_screen(&mut terminal, &mut shell, &mut metrics).expect("leave manager");

    let bytes = shell.output.written_text().expect("utf-8");
    assert_eq!(bytes.matches(ALTERNATE_SCREEN_ENTER_SEQUENCE).count(), 2);
    assert_eq!(bytes.matches("\x1b[?1049l").count(), 2);
    assert!(bytes.contains(&format!("{TERMINAL_TAKEOVER_RESET_SEQUENCE}\x1b[2J\x1b[H")));
}

#[test]
fn failed_terminal_takeover_transitions_keep_physical_ownership_armed() {
    let mut shell = TestShell::new(24, 80);
    shell.fail_writes = true;
    let mut metrics = Metrics::default();

    let mut leave_terminal = InteractiveTerminalState {
        alternate_screen_owner: AlternateScreenOwner::TerminalSession,
        ..InteractiveTerminalState::default()
    };
    assert_eq!(
        leave_terminal_session_screen(&mut leave_terminal, &mut shell, &mut metrics, None),
        Err(TerminalOutputError::Unsupported)
    );
    assert!(leave_terminal.terminal_session_screen_active());

    let mut handoff_terminal = InteractiveTerminalState {
        alternate_screen_owner: AlternateScreenOwner::TerminalSession,
        ..InteractiveTerminalState::default()
    };
    assert_eq!(
        handoff_terminal_session_to_subagent_manager(&mut handoff_terminal, &mut shell, &mut metrics, None),
        Err(AlternateScreenError::TerminalOutput(TerminalOutputError::Unsupported))
    );
    assert!(handoff_terminal.terminal_session_screen_active());
}
