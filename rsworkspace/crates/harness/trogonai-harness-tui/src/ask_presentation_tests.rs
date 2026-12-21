use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use trogonai_harness_host::terminal_mode::{RawTerminalMode, TerminalModeError};
use trogonai_harness_host::terminal_probe::{
    TerminalProbe, TerminalProbeError, parse_cursor_position, parse_terminal_background,
};
use trogonai_harness_host::terminal_window::{FixedTerminalWindow, NoTerminalWindow};
use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_types::lifecycle::ToolLifecycleEvent;
use trogonai_harness_types::{
    CommandProcessOutcome, FinishedTool, Layout, ProvisionalTool, StartedTool, ToolActivityKind, ToolCallId,
    ToolLifecycleId, ToolName, ToolOutcome, ToolOutcomeKind, ToolResultMemory, TurnFinished, TurnId,
    TurnPresentationOutcome, WindowSize,
};

use super::*;

#[derive(Default)]
struct RecordingOutput(Mutex<Vec<u8>>);

impl TerminalOutput for RecordingOutput {
    fn write_frame(&self, bytes: &[u8]) -> Result<(), trogonai_harness_host::terminal_output::TerminalFrameWriteError> {
        self.0
            .lock()
            .expect("recording output poisoned")
            .extend_from_slice(bytes);
        Ok(())
    }
}

fn recording_output() -> Arc<dyn TerminalOutput + Send + Sync> {
    Arc::new(RecordingOutput::default())
}

fn entry_raw_class(entry: &TranscriptEntry) -> Option<RawEntryClass> {
    match entry {
        TranscriptEntry::RawBytes { class, .. } => Some(*class),
        _ => None,
    }
}

fn test_layout() -> Layout {
    zero_footer_layout(Layout::from_geometry(12, 48, 12, 12, 12, 12, 12))
}

enum ProbeReply {
    Bytes(&'static [u8]),
    Timeout,
}

struct FakeTerminal {
    interactive: bool,
    cursor_reply: ProbeReply,
    background_reply: ProbeReply,
    interactive_checks: Cell<usize>,
    raw_entries: Cell<usize>,
    cursor_queries: Cell<usize>,
    background_queries: Cell<usize>,
    restored: Arc<AtomicBool>,
}

impl FakeTerminal {
    fn new(cursor_reply: ProbeReply) -> Self {
        Self {
            interactive: true,
            cursor_reply,
            background_reply: ProbeReply::Bytes(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\"),
            interactive_checks: Cell::new(0),
            raw_entries: Cell::new(0),
            cursor_queries: Cell::new(0),
            background_queries: Cell::new(0),
            restored: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl TerminalProbe for FakeTerminal {
    fn stdin_is_interactive(&self) -> bool {
        self.interactive_checks.set(self.interactive_checks.get() + 1);
        self.interactive
    }

    fn query_cursor_position(
        &self,
    ) -> Result<trogonai_harness_host::terminal_probe::TerminalPosition, TerminalProbeError> {
        self.cursor_queries.set(self.cursor_queries.get() + 1);
        match self.cursor_reply {
            ProbeReply::Bytes(bytes) => parse_cursor_position(bytes).ok_or(TerminalProbeError::InvalidResponse),
            ProbeReply::Timeout => Err(TerminalProbeError::TimedOut),
        }
    }

    fn query_background(&self) -> Result<TerminalBackground, TerminalProbeError> {
        self.background_queries.set(self.background_queries.get() + 1);
        match self.background_reply {
            ProbeReply::Bytes(bytes) => parse_terminal_background(bytes).ok_or(TerminalProbeError::InvalidResponse),
            ProbeReply::Timeout => Err(TerminalProbeError::TimedOut),
        }
    }
}

impl TerminalMode for FakeTerminal {
    fn ensure_interactive(&self) -> Result<(), TerminalModeError> {
        if self.interactive {
            Ok(())
        } else {
            Err(TerminalModeError::NotATerminal)
        }
    }

    fn enter_raw(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError> {
        self.raw_entries.set(self.raw_entries.get() + 1);
        Ok(Box::new(FakeRawMode {
            raw: true,
            restored: Arc::clone(&self.restored),
        }))
    }

    fn enter_raw_flushing(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError> {
        self.enter_raw()
    }
}

struct FakeRawMode {
    raw: bool,
    restored: Arc<AtomicBool>,
}

impl RawTerminalMode for FakeRawMode {
    fn is_raw(&self) -> bool {
        self.raw
    }

    fn restore(&mut self) -> Result<(), TerminalModeError> {
        self.raw = false;
        self.restored.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn reapply(&mut self) -> Result<(), TerminalModeError> {
        self.raw = true;
        Ok(())
    }
}

#[test]
fn probe_terminal_uses_the_reported_cursor_and_terminal_theme() {
    let terminal = FakeTerminal::new(ProbeReply::Bytes(b"\x1b[7;9R"));
    let result = probe_terminal(
        &terminal,
        &trogonai_harness_host::env::NoEnvironment,
        test_layout(),
        false,
    );

    assert_eq!(result.cursor, Position::new(7, 9).expect("position"));
    assert!(result.theme.is_light());
    assert_eq!(terminal.cursor_queries.get(), 1);
    assert_eq!(terminal.background_queries.get(), 1);
    assert!(terminal.restored.load(Ordering::SeqCst));
}

#[test]
fn probe_terminal_falls_back_after_a_garbage_cursor_reply_and_restores_raw_mode() {
    let terminal = FakeTerminal::new(ProbeReply::Bytes(b"garbage"));
    let result = probe_terminal(
        &terminal,
        &trogonai_harness_host::env::NoEnvironment,
        test_layout(),
        true,
    );

    assert_eq!(result.cursor, Position::new(test_layout().rows(), 1).unwrap());
    assert_eq!(terminal.cursor_queries.get(), 1);
    assert_eq!(terminal.background_queries.get(), 0);
    assert!(terminal.restored.load(Ordering::SeqCst));
}

#[test]
fn probe_terminal_falls_back_after_a_cursor_timeout_and_restores_raw_mode() {
    let terminal = FakeTerminal::new(ProbeReply::Timeout);
    let result = probe_terminal(
        &terminal,
        &trogonai_harness_host::env::NoEnvironment,
        test_layout(),
        true,
    );

    assert_eq!(result.cursor, Position::new(test_layout().rows(), 1).unwrap());
    assert_eq!(terminal.cursor_queries.get(), 1);
    assert!(terminal.restored.load(Ordering::SeqCst));
}

#[test]
fn probe_terminal_does_not_enter_raw_or_query_when_stdin_is_not_interactive() {
    let mut terminal = FakeTerminal::new(ProbeReply::Bytes(b"\x1b[7;9R"));
    terminal.interactive = false;
    let result = probe_terminal(
        &terminal,
        &trogonai_harness_host::env::NoEnvironment,
        test_layout(),
        false,
    );

    assert_eq!(result.cursor, Position::new(test_layout().rows(), 1).unwrap());
    assert_eq!(terminal.raw_entries.get(), 0);
    assert_eq!(terminal.interactive_checks.get(), 1);
    assert_eq!(terminal.cursor_queries.get(), 0);
    assert_eq!(terminal.background_queries.get(), 0);
}

fn init_test_options(
    output: Arc<dyn TerminalOutput + Send + Sync>,
    layout: Layout,
    terminal_window: Option<Arc<dyn TerminalWindow + Send + Sync>>,
) -> InitConfiguredOptions {
    InitConfiguredOptions {
        user: UserTurn::new("show **markdown**"),
        no_color: false,
        output,
        layout,
        start_cursor: Position::new(1, 1).unwrap(),
        sync_updates_enabled: true,
        history_reset_uses_ris: false,
        version: "test".to_owned(),
        theme: RenderTheme::default(),
        terminal_window,
    }
}

fn init_test_runtime(output: Arc<dyn TerminalOutput + Send + Sync>) -> Runtime {
    Runtime::init_configured(init_test_options(output, test_layout(), None)).expect("runtime initializes")
}

#[test]
fn ask_presentation_paints_minimal_prompt_and_assistant_into_footerless_frame() {
    let runtime = init_test_runtime(recording_output());
    runtime
        .push_text("\x1b[1manswer\x1b[22m\n")
        .expect("assistant text renders");
    runtime.finish().expect("finish restores terminal");

    assert!(runtime.entries().len() >= 3);
    assert!(matches!(runtime.entries()[0], TranscriptEntry::RawBytes { .. }));
    assert_eq!(entry_raw_class(&runtime.entries()[0]), Some(RawEntryClass::Welcome));
    assert!(matches!(runtime.entries()[1], TranscriptEntry::UserTurn { .. }));
    assert!(runtime.committed_frame_layout().footer_area.is_empty());
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
    assert!(runtime.shadow_has_cell(1, 1));
    assert!(runtime.output_length() > RESTORE_TERMINAL_SEQUENCE.len());
}

#[test]
fn ask_presentation_carries_light_theme_into_semantic_code_blocks() {
    let mut options = init_test_options(recording_output(), test_layout(), None);
    options.user = UserTurn::new("show code");
    options.theme = RenderTheme::new(true, None);
    let runtime = Runtime::init_configured(options).expect("runtime initializes");
    assert_eq!(runtime.retained_transcript_styles(), CodeHighlightTheme::Light);
}

#[test]
fn a_gfm_answer_table_keeps_its_grid_on_a_narrow_terminal() {
    let recorder = Arc::new(RecordingOutput::default());
    let runtime = init_test_runtime(recorder.clone());
    let mut ids = trogonai_harness_text::markdown_inline::LinkIds::new();
    let mut inline = trogonai_harness_text::markdown_inline::Inline::new(
        trogonai_harness_text::markdown_ansi::Theme::trogonai_dark(),
        &mut ids,
    );
    let table = trogonai_harness_text::markdown_block_render::parse_table_payload(
        &mut inline,
        "| Option | Effect |\n\
             |--------|--------|\n\
             | `--resume` | Reopens the most recent session in this directory with its history |\n\
             | `--fork` | Starts a new session from the chosen turn without touching the original |\n",
    )
    .expect("a table parses");

    let sink = runtime.semantic_sink();
    let mut delivery = std::pin::pin!(sink.table(table));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(delivery.as_mut().poll(&mut context).is_ready());
    runtime.finish().expect("finish restores terminal");

    let painted = String::from_utf8_lossy(&recorder.0.lock().expect("recording")).into_owned();
    assert!(painted.contains("┬"), "{painted}");
    assert!(painted.contains("Option"), "{painted}");
    assert!(!painted.contains("Option: "), "{painted}");
    assert!(!painted.contains("Effect: "), "{painted}");
    for word in ["Reopens", "history", "original"] {
        assert!(painted.contains(word), "{word}: {painted}");
    }
}

#[test]
fn ask_presentation_retains_streaming_write_failure_until_finish() {
    struct FailingOutput {
        inner: RecordingOutput,
        fail: Arc<std::sync::atomic::AtomicBool>,
    }

    impl TerminalOutput for FailingOutput {
        fn write_frame(
            &self,
            bytes: &[u8],
        ) -> Result<(), trogonai_harness_host::terminal_output::TerminalFrameWriteError> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(trogonai_harness_host::terminal_output::TerminalFrameWriteError::new(
                    0,
                    TerminalOutputError::Failed("closed".to_owned()),
                ));
            }
            self.inner.write_frame(bytes)
        }
    }

    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let output: Arc<dyn TerminalOutput + Send + Sync> = Arc::new(FailingOutput {
        inner: RecordingOutput::default(),
        fail: Arc::clone(&fail),
    });
    let mut options = init_test_options(output, test_layout(), None);
    options.user = UserTurn::new("show output");
    let runtime = Runtime::init_configured(options).expect("runtime initializes");
    fail.store(true, std::sync::atomic::Ordering::SeqCst);

    let observed = runtime.push_text("answer\n").expect_err("write fails");
    let finish_error = runtime.finish().expect_err("finish propagates failure");
    assert_eq!(observed.to_string(), finish_error.to_string());
}

struct SteppedTerminalWindow {
    sizes: [WindowSize; 2],
    step: std::sync::atomic::AtomicUsize,
}

impl SteppedTerminalWindow {
    fn new(initial: WindowSize, next: WindowSize) -> Self {
        Self {
            sizes: [initial, next],
            step: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl TerminalWindow for SteppedTerminalWindow {
    fn size(
        &self,
        _stream: TerminalStream,
    ) -> Result<WindowSize, trogonai_harness_host::terminal_window::TerminalWindowError> {
        let index = self
            .step
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .min(self.sizes.len() - 1);
        Ok(self.sizes[index])
    }
}

#[test]
fn refresh_geometry_leaves_layout_unchanged_when_dimensions_match() {
    let size = WindowSize::new(12, 48).expect("terminal size");
    let runtime = Runtime::init_configured(init_test_options(
        recording_output(),
        test_layout(),
        Some(Arc::new(FixedTerminalWindow::new(size))),
    ))
    .expect("runtime initializes");
    runtime.push_text("stable\n").expect("render with unchanged geometry");
    assert_eq!(runtime.terminal_layout().rows(), 12);
    assert_eq!(runtime.terminal_layout().cols(), 48);
}

#[test]
fn refresh_geometry_ignores_terminal_query_failures() {
    let runtime = Runtime::init_configured(init_test_options(
        recording_output(),
        test_layout(),
        Some(Arc::new(NoTerminalWindow)),
    ))
    .expect("runtime initializes");
    runtime.push_text("still renders\n").expect("query failure is ignored");
    assert_eq!(runtime.terminal_layout(), test_layout());
}

#[test]
fn refresh_geometry_updates_layout_when_terminal_grows() {
    let initial = WindowSize::new(12, 48).expect("initial size");
    let grown = WindowSize::new(20, 48).expect("grown size");
    let runtime = Runtime::init_configured(init_test_options(
        recording_output(),
        test_layout(),
        Some(Arc::new(SteppedTerminalWindow::new(initial, grown))),
    ))
    .expect("runtime initializes");
    runtime
        .push_text("resize me\n")
        .expect("render picks up resized geometry");
    assert_eq!(runtime.terminal_layout().rows(), 20);
    assert_eq!(runtime.terminal_layout().cols(), 48);
    assert_eq!(runtime.lock_inner().metrics.debounced_resizes(), 1);
}

#[test]
fn changed_geometry_records_resize_history_and_unchanged_geometry_does_not() {
    let mut shell = Shell::new(test_layout(), recording_output(), true, false, None);
    let mut metrics = Metrics::default();
    let grown = zero_footer_layout(Layout::from_geometry(20, 64, 20, 20, 20, 20, 20));

    apply_geometry_resize(&mut shell, &mut metrics, grown).expect("resize applies");
    apply_geometry_resize(&mut shell, &mut metrics, grown).expect("unchanged pass is inert");

    assert_eq!(shell.recorded_resizes, vec![(64, 20)]);
    assert_eq!(metrics.debounced_resizes(), 1);
}

#[test]
fn settled_geometry_uses_replay_mode_and_counts_the_resize_once() {
    let mut shell = Shell::new(test_layout(), recording_output(), true, false, None);
    shell.writer.store.owned_top_row = 6;
    shell.viewport.owned_top_row = 6;
    shell.viewport.viewport_top_row = 6;
    let mut metrics = Metrics::default();
    let grown = zero_footer_layout(Layout::from_geometry(20, 64, 20, 20, 20, 20, 20));

    apply_geometry_resize(&mut shell, &mut metrics, grown).expect("settled resize applies");

    assert!(shell.terminal_reset_pending);
    assert_eq!(shell.viewport.viewport_top_row, 1);
    assert!(shell.viewport.viewport_clear_pending);
    assert!(shell.transcript_paint_requested);
    assert_eq!(metrics.debounced_resizes(), 1);
}

#[test]
fn pending_width_reflow_uses_settled_replay_without_recording_an_unchanged_size() {
    let mut shell = Shell::new(test_layout(), recording_output(), true, false, None);
    shell.render_requests.pending_settled_width_reflow = true;
    let mut metrics = Metrics::default();

    apply_geometry_resize(&mut shell, &mut metrics, test_layout()).expect("pending settled replay applies");

    assert!(shell.recorded_resizes.is_empty());
    assert!(shell.terminal_reset_pending);
    assert!(shell.transcript_paint_requested);
    assert_eq!(
        shell.pending_resize_observation.expect("reset observation").phase,
        trogonai_harness_render::transcript_runtime::ResizeObservationPhase::ResetQueued
    );
    assert_eq!(metrics.debounced_resizes(), 1);
}

#[test]
fn push_tool_lifecycle_appends_tool_status_and_clears_pins_after_turn_finished() {
    let runtime = init_test_runtime(recording_output());
    let id = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("t-read").expect("call id"));
    runtime
        .push_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: id.clone(),
            presentation_group: None,
            reconciles: None,
            tool_name: ToolName::new("read_file").expect("tool name"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("started lifecycle renders");
    assert!(runtime.entries().iter().any(|entry| {
        matches!(
            entry,
            TranscriptEntry::RawBytes {
                class: RawEntryClass::ToolStatus,
                ..
            }
        )
    }));
    assert_eq!(runtime.lifecycle_pin_count(), 1);

    runtime
        .push_tool_lifecycle(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(1),
            outcome: TurnPresentationOutcome::Completed,
        }))
        .expect("turn finished renders and cleans up");
    assert_eq!(runtime.lifecycle_pin_count(), 0);
}

#[test]
fn push_tool_lifecycle_reconciles_a_provisional_call_into_its_authoritative_identity() {
    let runtime = init_test_runtime(recording_output());
    let provisional_call = ToolCallId::new("call-provisional").expect("call id");
    let authoritative_id =
        ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("call-authoritative").expect("call id"));
    runtime
        .push_tool_lifecycle(ToolLifecycleEvent::Provisional(ProvisionalTool {
            id: ToolLifecycleId::new(TurnId::new(1), provisional_call.clone()),
            presentation_group: None,
            tool_name: Some(ToolName::new("read_file").expect("tool name")),
            activity_kind: ToolActivityKind::Read,
        }))
        .expect("provisional lifecycle renders");
    assert_eq!(runtime.lifecycle_pin_count(), 1);

    runtime
        .push_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: authoritative_id.clone(),
            presentation_group: None,
            reconciles: Some(provisional_call),
            tool_name: ToolName::new("read_file").expect("tool name"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("authoritative lifecycle reconciles the provisional entry");

    // Reconciliation settles the provisional pin onto the authoritative
    // identity rather than opening a second one.
    assert_eq!(
        runtime.lifecycle_pin_count(),
        1,
        "reconciling a provisional call must not leave two pinned entries for one tool"
    );
    assert!(
        runtime.tool_detail(&authoritative_id).is_some(),
        "the retained detail record must be reachable under the authoritative identity"
    );
}

#[test]
fn push_tool_lifecycle_retains_terminal_outcome_and_result_in_the_detail_record() {
    let runtime = init_test_runtime(recording_output());
    let id = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("t-read").expect("call id"));
    runtime
        .push_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: id.clone(),
            presentation_group: None,
            reconciles: None,
            tool_name: ToolName::new("read_file").expect("tool name"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("started lifecycle renders");

    runtime
        .push_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
            id: id.clone(),
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "read 3 lines"),
            result: Some("line one\nline two\nline three".to_owned()),
            result_memory: None,
            command_artifact_handle: None,
        }))
        .expect("terminal lifecycle retains detail");

    let detail = runtime
        .tool_detail(&id)
        .expect("a terminal event must retain a detail record for its identity");
    assert_eq!(detail.outcome, Some(ToolOutcomeKind::Completed));
    assert_eq!(detail.result.as_deref(), Some("line one\nline two\nline three"));
}

#[test]
fn push_tool_lifecycle_associates_command_output_with_a_finished_command_activity() {
    let runtime = init_test_runtime(recording_output());
    let id = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("run-1").expect("call id"));
    runtime
        .push_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: id.clone(),
            presentation_group: None,
            reconciles: None,
            tool_name: ToolName::new("run_command").expect("tool name"),
            activity_kind: ToolActivityKind::Command,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("started lifecycle renders");

    runtime
        .push_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
            id: id.clone(),
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "exited 0"),
            result: Some("ok".to_owned()),
            result_memory: Some(
                ToolResultMemory::inline(2, 2, false).ending(CommandProcessOutcome::Exited { code: 0 }),
            ),
            command_artifact_handle: None,
        }))
        .expect("terminal lifecycle associates command output");

    let detail = runtime
        .tool_detail(&id)
        .expect("a finished command must retain a detail record");
    assert!(
        detail.command_output_entry_id.is_some(),
        "a command's terminal event must associate a command-output entry"
    );
    assert!(
        runtime.entries().iter().any(|entry| matches!(
            entry,
            TranscriptEntry::RawBytes {
                class: RawEntryClass::CommandOutput,
                ..
            }
        )),
        "the associated command-output entry must be retained in the transcript"
    );
}

#[test]
fn push_tool_lifecycle_releases_pins_immediately_for_a_paused_turn() {
    let runtime = init_test_runtime(recording_output());
    runtime
        .push_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("t-read").expect("call id")),
            presentation_group: None,
            reconciles: None,
            tool_name: ToolName::new("read_file").expect("tool name"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("started lifecycle renders");
    assert_eq!(runtime.lifecycle_pin_count(), 1);

    runtime
        .push_tool_lifecycle(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(1),
            outcome: TurnPresentationOutcome::Paused,
        }))
        .expect("a paused turn releases its pins");

    // A paused turn releases its pins directly instead of waiting for the
    // deferred batch finalization used by the other outcomes.
    assert_eq!(runtime.lifecycle_pin_count(), 0);
}

#[test]
fn push_tool_lifecycle_rejects_progress_for_unknown_tool() {
    let runtime = init_test_runtime(recording_output());
    let err = runtime
        .push_tool_lifecycle(ToolLifecycleEvent::Progress {
            id: ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("missing").expect("call id")),
            text: "half way".to_owned(),
        })
        .expect_err("unknown lifecycle");
    assert!(matches!(
        err,
        AskPresentationError::TranscriptRuntime(TranscriptRuntimeError::UnknownToolLifecycleIdentity)
    ));
}
