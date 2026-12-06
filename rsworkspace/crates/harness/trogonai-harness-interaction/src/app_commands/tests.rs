use std::sync::Mutex;

use async_trait::async_trait;
use trogonai_harness_host::{ClipboardError, NoClipboard};
use trogonai_harness_tooling::TRACE_CAPACITY;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::{ToolCall, ToolName, UserTurn};

use super::*;

#[test]
fn workspace_parser_preserves_paths_with_spaces_and_rejects_incomplete_actions() {
    assert_eq!(parse_workspace_command(""), Ok(None));
    assert_eq!(parse_workspace_command(" list "), Ok(None));
    assert_eq!(parse_workspace_command("clear"), Ok(Some(Action::Clear)));
    assert_eq!(
        parse_workspace_command(" add /tmp/shared project "),
        Ok(Some(Action::Add(PathBuf::from("/tmp/shared project"))))
    );
    assert_eq!(
        parse_workspace_command("remove\t/tmp/shared project"),
        Ok(Some(Action::Remove(PathBuf::from("/tmp/shared project"))))
    );
    for invalid in ["add", "remove", "unknown"] {
        assert_eq!(parse_workspace_command(invalid), Err(InvalidWorkspaceCommandError));
    }
}

#[test]
fn workspace_usage_names_the_command_without_a_duplicate_topic() {
    let mut host = WorkspaceHost::default();

    futures_executor::block_on(handle_workspace_command(&mut host, "invalid")).expect("usage publishes");

    assert_eq!(host.notices[0].topic, "");
    assert_eq!(host.notices[0].body, "usage: /workspace [add PATH|remove PATH|clear]");
}

#[test]
fn sound_parser_preserves_toggle_and_exact_levels() {
    assert_eq!(parse_sound_command("  \t"), ParsedSoundCommand::Toggle);
    assert_eq!(parse_sound_command("on"), ParsedSoundCommand::Set(SoundLevel::On));
    assert_eq!(parse_sound_command("off"), ParsedSoundCommand::Set(SoundLevel::Off));
    assert_eq!(parse_sound_command("max"), ParsedSoundCommand::Set(SoundLevel::Max));
    assert_eq!(parse_sound_command("max extra"), ParsedSoundCommand::Invalid);
}

#[test]
fn bare_sound_toggles_on_and_off_while_max_is_only_explicit() {
    let off = notification_change(true, true, true, ParsedSoundCommand::Toggle).expect("toggle is valid");
    assert_eq!(off.level, SoundLevel::Off);
    assert!(!off.turn_end);
    assert!(off.runtime_changed);

    let on = notification_change(false, false, true, ParsedSoundCommand::Toggle).expect("toggle is valid");
    assert_eq!(on.level, SoundLevel::On);
    assert!(!on.max);
}

#[test]
fn trace_notice_distinguishes_file_outcomes_without_a_feedback_cta() {
    let cases = [
        (
            TraceReportDisposition::CopiedFile("/tmp/trace.md"),
            "Trace copied to clipboard. Review and redact it before sharing.",
        ),
        (
            TraceReportDisposition::CopyFailed("/tmp/trace.md"),
            "Clipboard copy failed. Trace saved at /tmp/trace.md. Review and redact it before sharing.",
        ),
        (
            TraceReportDisposition::Saved("/tmp/trace.md"),
            "Trace saved at /tmp/trace.md. Review and redact it before sharing.",
        ),
        (TraceReportDisposition::Unavailable, "Could not create trace."),
    ];
    for (disposition, expected) in cases {
        let actual = format_trace_notice(disposition);
        assert_eq!(actual, expected);
        assert!(!actual.contains("feedback"));
    }
}

#[test]
fn retained_protocol_diagnostics_are_masked_only_for_display() {
    let raw = "request failed Authorization: Bearer sk-abcdefghijklmnop".to_owned();
    let displayed = masked_display_diagnostic(raw.clone());

    assert_eq!(displayed, "request failed Authorization: [redacted]");
    assert!(raw.contains("sk-abcdefghijklmnop"));
}

#[test]
fn session_title_summary_reports_retained_generation_outcome() {
    let idle = write_session_title_summary(SessionTitleGenerationSummary {
        setting_enabled: Some(true),
        status: "none",
        ..SessionTitleGenerationSummary::default()
    });
    assert!(idle.contains("setting: true"));
    assert!(idle.contains("title: (none)"));
    assert!(idle.contains("generation: status=none"));

    let failed = write_session_title_summary(SessionTitleGenerationSummary {
        setting_enabled: Some(true),
        status: "failed",
        session_id: Some("abc123sess"),
        model: Some("openai/gpt-5.6-luna"),
        reason: Some("transport_error"),
        detail: Some("ConnectionRefused"),
        elapsed_ms: Some(15_001),
        ..SessionTitleGenerationSummary::default()
    });
    assert!(failed.contains(
            "generation: status=failed session=abc123sess model=openai/gpt-5.6-luna reason=transport_error detail=ConnectionRefused elapsed=15001ms"
        ));
}

#[test]
fn trace_text_strips_ansi_filters_banners_and_masks_secrets() {
    let rendered = render_timeline_entry_body("\x1b[31mvisible\x1b[0m\r\n░░░\nPASSWORD=abcdefghijklmnop\n---");
    assert!(rendered.contains("visible"));
    assert!(rendered.contains("PASSWORD=[redacted]"));
    assert!(!rendered.contains("\x1b"));
    assert!(!rendered.contains('░'));
    assert!(!rendered.contains("---"));
}

#[test]
fn first_preview_skips_empty_and_marker_lines() {
    assert_eq!(
        first_useful_preview_line("<path>x</path>\n:\n  useful\nlater"),
        "<path>x</path>"
    );
    assert_eq!(first_useful_preview_line("\n:\n  useful\nlater"), "useful");
}

#[derive(Default)]
struct Admission {
    stream: bool,
    review: bool,
    processing: bool,
    held: bool,
    releases: usize,
    refreshes: usize,
}

impl WorkspaceMutationHost for Admission {
    fn stream_active(&self) -> bool {
        self.stream
    }

    fn queued_prompt_review_active(&self) -> bool {
        self.review
    }

    fn try_hold_turn_start(&mut self) -> bool {
        if self.processing {
            return false;
        }
        self.held = true;
        true
    }

    fn release_turn_start_hold(&mut self) {
        self.held = false;
        self.releases += 1;
    }
}

#[test]
fn workspace_refresh_waits_for_stream_review_and_processing_to_finish() {
    for blocked in 0..3 {
        let mut host = Admission {
            stream: blocked == 0,
            review: blocked == 1,
            processing: blocked == 2,
            ..Admission::default()
        };
        refresh_workspace_availability_for_list(&mut host, |host| host.refreshes += 1);
        assert_eq!(host.refreshes, 0);
        assert_eq!(host.releases, 0);
    }

    let mut idle = Admission::default();
    refresh_workspace_availability_for_list(&mut idle, |host| host.refreshes += 1);
    assert_eq!(idle.refreshes, 1);
    assert_eq!(idle.releases, 1);
    assert!(!idle.held);
}

#[derive(Default)]
struct WorkspaceHost {
    admission: Admission,
    refresh_error: Option<String>,
    execution: Option<Result<WorkspaceCommandResult<&'static str>, WorkspaceCommandFailure>>,
    installed: Vec<&'static str>,
    notices: Vec<SemanticNotice>,
}

impl WorkspaceMutationHost for WorkspaceHost {
    fn stream_active(&self) -> bool {
        self.admission.stream_active()
    }

    fn queued_prompt_review_active(&self) -> bool {
        self.admission.queued_prompt_review_active()
    }

    fn try_hold_turn_start(&mut self) -> bool {
        self.admission.try_hold_turn_start()
    }

    fn release_turn_start_hold(&mut self) {
        self.admission.release_turn_start_hold();
    }
}

#[async_trait(?Send)]
impl WorkspaceCommandHost for WorkspaceHost {
    type Access = &'static str;
    type Error = ();

    async fn refresh_workspace_access(&mut self) -> Result<(), String> {
        self.refresh_error.take().map_or(Ok(()), Err)
    }

    async fn execute_workspace_action(
        &mut self,
        _action: Action,
    ) -> Result<WorkspaceCommandResult<Self::Access>, WorkspaceCommandFailure> {
        self.execution.take().expect("configured result")
    }

    fn install_workspace_access(&mut self, access: Self::Access) {
        self.installed.push(access);
    }

    fn render_workspace_snapshot(&self, mutation: Option<&Mutation>) -> String {
        format!(
            "primary=/workspace mutation={}",
            mutation.map_or("list", |value| value.action().label())
        )
    }

    fn write_workspace_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.notices.push(notice);
        Ok(())
    }
}

#[test]
fn workspace_command_holds_admission_through_refresh_and_maps_failures() {
    let mut list = WorkspaceHost::default();
    futures_executor::block_on(handle_workspace_command(&mut list, "list")).expect("list publishes");
    assert_eq!(list.notices[0].body, "primary=/workspace mutation=list");
    assert_eq!(list.admission.releases, 1);

    let mut failed = WorkspaceHost {
        execution: Some(Err(WorkspaceCommandFailure {
            phase: FailurePhase::Commit,
            reason: "disk full".to_owned(),
        })),
        ..WorkspaceHost::default()
    };
    futures_executor::block_on(handle_workspace_command(&mut failed, "add /tmp/shared")).expect("failure is a notice");
    assert_eq!(failed.notices[0].body, "Workspace settings were not changed: disk full");
    assert_eq!(failed.notices[0].tone, NoticeTone::Error);
    assert_eq!(failed.admission.releases, 1);
}

#[test]
fn workspace_command_installs_reconciled_access_and_reports_uncertainty() {
    let mut host = WorkspaceHost {
        execution: Some(Ok(WorkspaceCommandResult::Intended("updated"))),
        ..WorkspaceHost::default()
    };
    futures_executor::block_on(handle_workspace_command(&mut host, "clear")).expect("reconciliation publishes");
    assert_eq!(host.installed, ["updated"]);
    assert_eq!(host.notices[0].tone, NoticeTone::Warning);
    assert!(host.notices[0].body.contains("match the requested update"));
}

#[test]
fn user_preference_resolution_preserves_announce_policy() {
    let patch = UserSettingsPatch::default();
    let attempt = CommitAttempt::Answered(trogonai_harness_config::CommitOutcome::Unchanged);
    let detailed = DetailedSettings::default();
    let announced = persist_user_preferences("fast", &patch, &attempt, true, true, Ok(&detailed));
    assert_eq!(announced.len(), 1);
    assert!(announced[0].body.contains("saved to user settings"));
    let silent = persist_user_preferences("fast", &patch, &attempt, true, false, Ok(&detailed));
    assert!(silent.is_empty());
}

#[derive(Default)]
struct SettingsHost {
    state: SettingsCatalogState,
    persisted: Vec<(&'static str, UserSettingsPatch, bool, bool)>,
    delegated: Vec<Change>,
    notices: Vec<SemanticNotice>,
    footer: usize,
    transcript: usize,
}

impl SettingsCommandHost for SettingsHost {
    type Error = ();

    fn settings_state(&self) -> &SettingsCatalogState {
        &self.state
    }

    fn settings_state_mut(&mut self) -> &mut SettingsCatalogState {
        &mut self.state
    }

    fn persist_user_preferences(
        &mut self,
        label: &'static str,
        patch: UserSettingsPatch,
        runtime_changed: bool,
        announce_commit: bool,
    ) -> Result<(), Self::Error> {
        self.persisted.push((label, patch, runtime_changed, announce_commit));
        Ok(())
    }

    fn apply_delegated_settings_change(&mut self, change: Change) -> Result<(), Self::Error> {
        self.delegated.push(change);
        Ok(())
    }

    fn write_settings_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.notices.push(notice);
        Ok(())
    }

    fn request_footer_render(&mut self) {
        self.footer += 1;
    }

    fn request_transcript_render(&mut self) {
        self.transcript += 1;
    }
}

#[test]
fn settings_snapshot_preserves_every_live_field() {
    let state = SettingsCatalogState {
        statusline_workspace: true,
        sound_level: SoundLevel::Max,
        collapse_tool_calls: true,
        ..SettingsCatalogState::default()
    };
    let snapshot = settings_catalog_snapshot(&state);
    assert!(snapshot.statusline_workspace);
    assert_eq!(snapshot.sound_level, SoundLevel::Max);
    assert!(snapshot.collapse_tool_calls);
    assert!(snapshot.session_titles);
}

#[test]
fn settings_changes_update_runtime_before_persisting_and_announce_state() {
    let mut host = SettingsHost::default();
    apply_settings_catalog_change(&mut host, Change::CollapseToolCalls(true)).expect("change applies");
    assert!(host.state.collapse_tool_calls);
    assert_eq!(host.persisted[0].0, "collapse tool calls");
    assert_eq!(host.persisted[0].1.collapse_tool_calls, Some(true));
    assert!(host.persisted[0].2);
    assert!(host.persisted[0].3);
    assert_eq!(host.transcript, 1);
}

#[test]
fn menu_changes_suppress_routine_save_notices_and_redraw_once() {
    let mut host = SettingsHost::default();
    apply_settings_catalog_menu_change(&mut host, Change::StatuslineWorkspace(true)).expect("change applies");
    assert!(host.state.statusline_workspace);
    assert!(!host.persisted[0].3);
    assert!(host.notices.is_empty());
    assert_eq!(host.footer, 1);
}

#[test]
fn sound_choices_persist_canonical_public_values() {
    let mut host = SettingsHost::default();
    handle_notifications_command(&mut host, SoundLevel::Max).expect("sound applies");
    assert_eq!(host.state.sound_level, SoundLevel::Max);
    assert_eq!(host.persisted[0].1.notification_turn_end, Some(true));
    assert_eq!(host.persisted[0].1.notification_max, Some(true));
    assert_eq!(host.notices[0].body, "max");
}

#[derive(Default)]
struct RecordingClipboard(Mutex<Vec<String>>);

#[async_trait]
impl Clipboard for RecordingClipboard {
    async fn copy(&self, text: &str) -> Result<(), ClipboardError> {
        self.0.lock().expect("clipboard lock").push(text.to_owned());
        Ok(())
    }
}

#[test]
fn copy_routes_exact_reply_bytes_and_reports_missing_or_failed_hosts() {
    let clipboard = RecordingClipboard::default();
    let copied = futures_executor::block_on(copy_last_reply(&clipboard, Some("reply\nexact bytes")));
    assert_eq!(copied.body, "Copied to clipboard.");
    assert_eq!(
        clipboard.0.lock().expect("clipboard lock").as_slice(),
        ["reply\nexact bytes"]
    );

    let missing = futures_executor::block_on(copy_last_reply(&clipboard, None));
    assert_eq!(missing.body, "No assistant reply to copy.");
    let failed = futures_executor::block_on(copy_last_reply(&NoClipboard, Some("reply")));
    assert_eq!(failed.body, "Failed to copy to clipboard.");
    assert_eq!(failed.tone, NoticeTone::Error);
}

#[test]
fn statusline_parser_and_toggle_use_contract_names() {
    assert_eq!(parse_statusline_item(" context "), Some(StatuslineItem::Context));
    assert_eq!(parse_statusline_item("unknown"), None);
    assert_eq!(
        statusline_item_for_setting(SettingId::StatuslineSession),
        Some(StatuslineItem::Session)
    );

    let mut host = SettingsHost {
        state: SettingsCatalogState {
            statusline_workspace: true,
            ..SettingsCatalogState::default()
        },
        ..SettingsHost::default()
    };
    handle_statusline_slash_command(&mut host, "workspace").expect("toggle applies");
    assert!(!host.state.statusline_workspace);
    assert_eq!(host.notices[0].body, "workspace: off");
}

#[test]
fn statusline_plan_turns_the_plan_limit_on_and_saves_it_under_plan() {
    assert_eq!(parse_statusline_item("plan"), Some(StatuslineItem::Plan));
    assert_eq!(
        statusline_item_for_setting(SettingId::StatuslinePlan),
        Some(StatuslineItem::Plan)
    );
    let mut host = SettingsHost::default();

    handle_statusline_slash_command(&mut host, "plan").expect("toggle applies");

    assert!(host.state.statusline_plan);
    assert_eq!(host.notices[0].body, "plan: on");
    let saved = host.persisted[0].1.statusline_item.expect("a status-line write");
    assert_eq!(saved.item, StatuslineItem::Plan);
    assert!(saved.enabled);
    assert_eq!(saved.item.label(), "plan");
}

#[test]
fn statusline_usage_names_the_command_without_a_duplicate_topic() {
    let mut host = SettingsHost::default();

    handle_statusline_slash_command(&mut host, "unknown").expect("usage publishes");

    assert_eq!(host.notices[0].topic, "");
    assert_eq!(
        host.notices[0].body,
        "usage: /statusline [context|session|workspace|plan]"
    );
}

#[test]
fn trace_text_normalizes_internal_search_aliases() {
    let neutralized = write_trace_text_neutralized(
        "name=exa_search call_id=exa_search_0 fallback=parallel_search legacy=perplexity_search visible=web_search",
    );
    assert_eq!(
        neutralized,
        "name=web_search call_id=web_search_0 fallback=web_search legacy=web_search visible=web_search"
    );
}

#[test]
fn trace_provider_tool_projection_keeps_the_most_recent_bounded_calls() {
    let call_count = TRACE_CAPACITY + 1;
    let mut calls = Vec::with_capacity(call_count);
    for index in 0..call_count {
        let id = if index == 0 {
            "oldest"
        } else if index + 1 == call_count {
            "newest"
        } else {
            "middle"
        };
        calls.push(ToolCall::provider_executed(
            ToolCallId::new(id).expect("call id"),
            ToolName::new("exa_search").expect("tool name"),
            "{}".to_owned(),
            String::new(),
        ));
    }
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("search"), "answer");
    turn.execution.tool_steps = vec![trogonai_harness_types::ToolExecutionStep::new(calls, Vec::new())];
    let turn = HistoryTurn::Assistant(Box::new(turn));
    let mut summaries = vec![
        ProviderToolCallSummary {
            call_id: ToolCallId::new("placeholder").expect("call id"),
            status: None,
        };
        TRACE_CAPACITY
    ];
    let count = project_provider_tool_calls(std::slice::from_ref(&turn), &mut summaries);
    assert_eq!(count, TRACE_CAPACITY);
    assert_eq!(summaries[0].call_id.as_str(), "middle");
    assert_eq!(summaries[count - 1].call_id.as_str(), "newest");
}

#[test]
fn trace_labels_observed_and_billed_search_usage_independently() {
    assert_eq!(
        write_search_usage_summary(3, 1),
        "web_search_requests_total: 3 (observed)\n\
             billable_web_search_calls: 1 (billed)\n"
    );
}

#[test]
fn mcp_reload_notice_matches_contract_shapes() {
    assert_eq!(
        format_mcp_published_reload(McpPublishedReloadNotice {
            health: McpReloadHealth::Ready,
            configured_server_count: 0,
            unavailable_server_names: &[],
        }),
        "MCP configuration reloaded. No servers are configured."
    );
    assert_eq!(
        format_mcp_published_reload(McpPublishedReloadNotice {
            health: McpReloadHealth::Degraded,
            configured_server_count: 2,
            unavailable_server_names: &["alpha"],
        }),
        "MCP configuration reloaded, but server 'alpha' is unavailable. Run /mcp list for details."
    );
}

#[test]
fn shell_accepts_only_reload() {
    for rest in ["", "now", "reload now"] {
        let notice = shell_command(None, rest);
        assert_eq!(notice.tone, NoticeTone::Error);
        assert_eq!(notice.body, "usage: /shell reload");
    }
    let notice = shell_command(None, " \treload ");
    assert_eq!(notice.topic, "shell");
    assert_eq!(notice.tone, NoticeTone::Neutral);
    assert!(notice.body.contains("Remembered command approvals were reset."));
}
