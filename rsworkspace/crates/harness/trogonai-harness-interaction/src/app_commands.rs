//! Application-level slash-command behavior.

use std::marker::PhantomData;
use std::path::PathBuf;

use async_trait::async_trait;
use trogonai_harness_commands::settings_notice::{
    CommitAnnouncement, ReportedFailure, RuntimeChange, user_settings_commit_notice,
    user_settings_commit_unknown_source_notice, user_settings_failure_notice,
};
use trogonai_harness_commands::{CommandHandlers, SLASH_REGISTRY};
use trogonai_harness_config::{
    Change, CommitAttempt, DetailedSettings, SettingId, Snapshot, SoundLevel, StatuslineItem, StatuslineItemPatch,
    UserSettingsPatch,
};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::Clipboard;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_tooling::is_provider_search_alias;
use trogonai_harness_tooling::shell_snapshot::{DirtyReason, ShellSnapshots};
use trogonai_harness_types::HistoryTurn;
use trogonai_harness_types::{ModelId, PersistedToolStatus, Provenance, ReasoningEffort, ToolCallId};
use trogonai_harness_types::{NoticeTone, SemanticNotice};
use trogonai_harness_workspace::{Action, FailurePhase, Mutation};

use crate::app_session_runtime::ResumeHandoffIntent;

use crate::constants::{TRACE_TOOL_ARGS_MAX_BYTES, TRACE_TRANSCRIPT_MAX_LINE_BYTES};

/// Why a workspace slash argument is not an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("use: /workspace [add PATH|remove PATH|clear]")]
pub struct InvalidWorkspaceCommandError;

/// Former name of [`InvalidWorkspaceCommandError`].
pub type InvalidWorkspaceCommand = InvalidWorkspaceCommandError;

/// Where a generated trace ended up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceReportDisposition<'path> {
    /// The report file was copied to the clipboard.
    CopiedFile(&'path str),
    /// Clipboard copying failed, but the report remains in this file.
    CopyFailed(&'path str),
    /// The report was saved to this file.
    Saved(&'path str),
    /// No report could be created.
    Unavailable,
}

/// The result of interpreting `/sound`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParsedSoundCommand {
    /// A bare command toggles ordinary sound.
    Toggle,
    /// An explicit level replaces all sound switches.
    Set(SoundLevel),
    /// The argument does not name one accepted level.
    Invalid,
}

/// The notification switches produced by a sound command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotificationChange {
    /// The level announced to the person.
    pub level: SoundLevel,
    /// Whether turn-end sounds are enabled.
    pub turn_end: bool,
    /// Whether attention-required sounds are enabled.
    pub attention_required: bool,
    /// Whether maximum sound is enabled.
    pub max: bool,
    /// Whether applying these switches changes live state.
    pub runtime_changed: bool,
}

/// Live application fields projected into the settings catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsCatalogState {
    /// Selected model, when one is active.
    pub model: Option<ModelId>,
    /// Selected reasoning effort.
    pub effort: ReasoningEffort,
    /// Reasoning efforts the selected model offers.
    pub reasoning_efforts: Vec<ReasoningEffort>,
    /// Whether fast inference is enabled.
    pub fast_mode: bool,
    /// Whether the selected model offers fast inference.
    pub supports_fast_mode: bool,
    /// Active permission mode.
    pub permission_mode: PermissionMode,
    /// Statusline context visibility.
    pub statusline_context: bool,
    /// Statusline session visibility.
    pub statusline_session: bool,
    /// Statusline workspace visibility.
    pub statusline_workspace: bool,
    /// Statusline plan-limit visibility.
    pub statusline_plan: bool,
    /// Whether slash results are grouped.
    pub slash_menu_categories: bool,
    /// Whether a group of tool calls is shown as one line.
    pub collapse_tool_calls: bool,
    /// Whether the runtime names a session from its first prompt.
    pub session_titles: bool,
    /// Whether startup restores scrollback.
    pub startup_scrollback: bool,
    /// Whether accepted prompts enter history.
    pub prompt_history: bool,
    /// Current notification level.
    pub sound_level: SoundLevel,
}

impl Default for SettingsCatalogState {
    fn default() -> Self {
        let snapshot = Snapshot::default();
        Self {
            model: snapshot.model,
            effort: snapshot.effort,
            reasoning_efforts: snapshot.reasoning_efforts,
            fast_mode: snapshot.fast_mode,
            supports_fast_mode: snapshot.supports_fast_mode,
            permission_mode: snapshot.permission_mode,
            statusline_context: snapshot.statusline_context,
            statusline_session: snapshot.statusline_session,
            statusline_workspace: snapshot.statusline_workspace,
            statusline_plan: snapshot.statusline_plan,
            slash_menu_categories: snapshot.slash_menu_categories,
            collapse_tool_calls: snapshot.collapse_tool_calls,
            session_titles: snapshot.session_titles,
            startup_scrollback: snapshot.startup_scrollback,
            prompt_history: snapshot.prompt_history,
            sound_level: snapshot.sound_level,
        }
    }
}

/// Effects used while applying a settings-catalog choice.
pub trait SettingsCommandHost {
    /// Error returned by persistence or delegated command behavior.
    type Error;

    /// Current settings-catalog state.
    fn settings_state(&self) -> &SettingsCatalogState;

    /// Mutable settings-catalog state.
    fn settings_state_mut(&mut self) -> &mut SettingsCatalogState;

    /// Persists user-scoped settings and reports their outcome.
    fn persist_user_preferences(
        &mut self,
        label: &'static str,
        patch: UserSettingsPatch,
        runtime_changed: bool,
        announce_commit: bool,
    ) -> Result<(), Self::Error>;

    /// Applies settings whose behavior belongs to another runtime.
    fn apply_delegated_settings_change(&mut self, change: Change) -> Result<(), Self::Error>;

    /// Writes a semantic notice.
    fn write_settings_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;

    /// Requests a footer redraw.
    fn request_footer_render(&mut self);

    /// Requests a transcript redraw.
    fn request_transcript_render(&mut self);
}

/// Application behavior needed to replace a progress notice.
pub trait ReplaceableNoticeHost {
    /// Error returned while recording or rendering a notice.
    type Error;

    /// Replaces an existing notice, returning whether it still existed.
    fn replace_domain_notice(&mut self, entry_id: u32, notice: SemanticNotice) -> Result<bool, Self::Error>;

    /// Appends a notice when the replaceable entry no longer exists.
    fn append_domain_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;

    /// Requests a transcript render after the notice changes.
    fn request_transcript_render(&mut self);
}

/// Application state changed by a quit command.
pub trait ResumeExitHost {
    /// Records why shutdown should preserve a resumable session.
    fn set_resume_handoff_intent(&mut self, intent: ResumeHandoffIntent);

    /// Requests application shutdown.
    fn request_exit(&mut self);
}

/// Admission seam used before workspace access is changed or refreshed.
pub trait WorkspaceMutationHost {
    /// Whether provider output is currently streaming.
    fn stream_active(&self) -> bool;

    /// Whether a queued prompt is being reviewed.
    fn queued_prompt_review_active(&self) -> bool {
        false
    }

    /// Holds turn admission if no prompt is processing or queued.
    fn try_hold_turn_start(&mut self) -> bool;

    /// Releases a successful turn-admission hold.
    fn release_turn_start_hold(&mut self);
}

/// Why a workspace command did not complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceCommandFailure {
    /// The stage at which execution stopped.
    pub phase: FailurePhase,
    /// Person-readable reason.
    pub reason: String,
}

/// Result of committing and reconciling a workspace command.
#[derive(Clone, Debug)]
pub enum WorkspaceCommandResult<Access> {
    /// The requested update was confirmed.
    Applied {
        /// New runtime access.
        access: Access,
        /// What changed.
        mutation: Mutation,
    },
    /// Durability was uncertain, but the file matches the requested state.
    Intended(Access),
    /// Durability was uncertain, and the file matches the previous state.
    Previous(Access),
    /// The settings file matched neither known state.
    Unconfirmed,
}

/// Effects needed by the workspace slash command.
#[async_trait(?Send)]
pub trait WorkspaceCommandHost: WorkspaceMutationHost {
    /// Runtime workspace access representation.
    type Access;
    /// Host-level error while publishing a notice.
    type Error;

    /// Refreshes availability before listing.
    async fn refresh_workspace_access(&mut self) -> Result<(), String>;

    /// Stages, commits, and reconciles one mutation.
    async fn execute_workspace_action(
        &mut self,
        action: Action,
    ) -> Result<WorkspaceCommandResult<Self::Access>, WorkspaceCommandFailure>;

    /// Installs reconciled access into the running application.
    fn install_workspace_access(&mut self, access: Self::Access);

    /// Renders the current workspace scope and optional mutation.
    fn render_workspace_snapshot(&self, mutation: Option<&Mutation>) -> String;

    /// Publishes one workspace notice.
    fn write_workspace_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;
}

/// Type-level command facade.
pub struct Handlers<App>(PhantomData<fn() -> App>);

impl<App: CommandHandlers> Handlers<App> {
    /// Routes one command through the active slash registry.
    ///
    /// # Errors
    ///
    /// Returns the selected application handler's error.
    pub fn route(app: &mut App, command: &str) -> Result<(), App::Error> {
        trogonai_harness_commands::route(SLASH_REGISTRY, app, command)
    }
}

/// Replaces a trace progress entry or appends the final notice if it vanished.
///
/// # Errors
///
/// Returns an application notice error.
pub fn finish_trace_notice<H: ReplaceableNoticeHost>(
    host: &mut H,
    entry_id: u32,
    tone: NoticeTone,
    body: impl Into<String>,
) -> Result<(), H::Error> {
    let notice = SemanticNotice::new("", tone, body);
    if !host.replace_domain_notice(entry_id, notice.clone())? {
        host.append_domain_notice(notice)?;
    }
    host.request_transcript_render();
    Ok(())
}

/// Formats the final trace-report notice.
#[must_use]
pub fn format_trace_notice(disposition: TraceReportDisposition<'_>) -> String {
    match disposition {
        TraceReportDisposition::CopiedFile(_) => {
            "Trace copied to clipboard. Review and redact it before sharing.".to_owned()
        }
        TraceReportDisposition::CopyFailed(path) => {
            format!("Clipboard copy failed. Trace saved at {path}. Review and redact it before sharing.")
        }
        TraceReportDisposition::Saved(path) => {
            format!("Trace saved at {path}. Review and redact it before sharing.")
        }
        TraceReportDisposition::Unavailable => "Could not create trace.".to_owned(),
    }
}

/// Masks a retained protocol diagnostic before terminal display.
#[must_use]
pub fn masked_display_diagnostic(diagnostic: String) -> String {
    trogonai_harness_text::mask_secrets(&diagnostic).into_string()
}

/// Retained state of the most recent session-title generation attempt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionTitleGenerationSummary<'a> {
    /// Whether generated session titles are enabled.
    pub setting_enabled: Option<bool>,
    /// Current cached title.
    pub title: Option<&'a str>,
    /// Generation state name.
    pub status: &'a str,
    /// Session targeted by the attempt.
    pub session_id: Option<&'a str>,
    /// Model used by the attempt.
    pub model: Option<&'a str>,
    /// Failure or drop reason.
    pub reason: Option<&'a str>,
    /// Static or host error detail.
    pub detail: Option<&'a str>,
    /// Elapsed milliseconds when known.
    pub elapsed_ms: Option<i64>,
}

/// Formats the session-title section retained in a trace report.
#[must_use]
pub fn write_session_title_summary(summary: SessionTitleGenerationSummary<'_>) -> String {
    let mut output = String::from("\n## Session Title\n");
    if let Some(enabled) = summary.setting_enabled {
        output.push_str("setting: ");
        output.push_str(bool_label(enabled));
        output.push('\n');
    }
    output.push_str("title: ");
    match summary.title {
        Some(title) if !title.is_empty() => {
            output.push_str(trogonai_harness_text::mask_secrets(title).as_str());
        }
        _ => output.push_str("(none)"),
    }
    output.push_str("\ngeneration: status=");
    output.push_str(summary.status);
    for (label, value) in [
        ("session", summary.session_id),
        ("model", summary.model),
        ("reason", summary.reason),
        ("detail", summary.detail),
    ] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            output.push(' ');
            output.push_str(label);
            output.push('=');
            output.push_str(trogonai_harness_text::mask_secrets(value).as_str());
        }
    }
    if let Some(elapsed_ms) = summary.elapsed_ms.filter(|elapsed| *elapsed >= 0) {
        output.push_str(" elapsed=");
        output.push_str(&elapsed_ms.to_string());
        output.push_str("ms");
    }
    output.push('\n');
    output
}

/// Resolves a user-settings write into the notices the interactive surface
/// must publish.
#[must_use]
pub fn persist_user_preferences(
    label: &str,
    patch: &UserSettingsPatch,
    attempt: &CommitAttempt,
    runtime_changed: bool,
    announce_commit: bool,
    detailed: Result<&DetailedSettings, ReportedFailure>,
) -> Vec<SemanticNotice> {
    match attempt {
        CommitAttempt::Failed(failure) => vec![user_settings_failure_notice(
            label,
            failure,
            if runtime_changed {
                RuntimeChange::Applied
            } else {
                RuntimeChange::NotApplied
            },
        )],
        CommitAttempt::Answered(outcome) => {
            let notice = match detailed {
                Ok(settings) => user_settings_commit_notice(
                    label,
                    patch,
                    outcome,
                    None,
                    if announce_commit {
                        CommitAnnouncement::Saved
                    } else {
                        CommitAnnouncement::OnlyWarnings
                    },
                    settings,
                )
                .into_notice(),
                Err(failure) => Some(user_settings_commit_unknown_source_notice(
                    label, outcome, None, failure,
                )),
            };
            notice.into_iter().collect()
        }
    }
}

/// Executes `/shell`: a reload makes the next command start its shell from
/// the startup files and retires remembered command approvals.
pub fn shell_command(owner: Option<&ShellSnapshots>, rest: &str) -> SemanticNotice {
    if trim_horizontal(rest) != "reload" {
        return SemanticNotice::new("", NoticeTone::Error, "usage: /shell reload");
    }
    if let Some(owner) = owner {
        owner.mark_dirty(DirtyReason::UserReload);
    }
    SemanticNotice::new(
        "shell",
        NoticeTone::Neutral,
        "The next command reloads your shell startup files. Remembered command approvals were reset.",
    )
}

/// The startup notice owed to the person, at most once per fallback.
pub fn shell_snapshot_notice(owner: Option<&ShellSnapshots>) -> Option<SemanticNotice> {
    let notice = owner?.take_person_notice()?;
    Some(SemanticNotice::new(
        "shell",
        NoticeTone::Warning,
        notice.as_str().to_owned(),
    ))
}

/// Parses the payload accepted by `/workspace`.
///
/// An empty payload and `list` both request a snapshot rather than a mutation.
///
/// # Errors
///
/// Returns [`InvalidWorkspaceCommandError`] for unknown or incomplete actions.
pub fn parse_workspace_command(rest: &str) -> Result<Option<Action>, InvalidWorkspaceCommandError> {
    let trimmed = trim_horizontal(rest);
    if trimmed.is_empty() || trimmed == "list" {
        return Ok(None);
    }
    if trimmed == "clear" {
        return Ok(Some(Action::Clear));
    }
    for verb in ["add", "remove"] {
        let Some(after) = trimmed.strip_prefix(verb) else {
            continue;
        };
        let Some(first) = after.chars().next() else {
            continue;
        };
        if !first.is_ascii_whitespace() {
            continue;
        }
        let path = trim_horizontal(after);
        if path.is_empty() {
            return Err(InvalidWorkspaceCommandError);
        }
        let path = PathBuf::from(path);
        return Ok(Some(if verb == "add" {
            Action::Add(path)
        } else {
            Action::Remove(path)
        }));
    }
    Err(InvalidWorkspaceCommandError)
}

/// Executes `/workspace`, including admission, reconciliation, and snapshot
/// publication.
///
/// # Errors
///
/// Returns only failures from publishing notices. Workspace operation failures
/// are converted to notices, matching the interactive command contract.
pub async fn handle_workspace_command<H: WorkspaceCommandHost>(host: &mut H, rest: &str) -> Result<(), H::Error> {
    let action = match parse_workspace_command(rest) {
        Ok(action) => action,
        Err(_) => {
            return host.write_workspace_notice(SemanticNotice::new(
                "",
                NoticeTone::Error,
                "usage: /workspace [add PATH|remove PATH|clear]",
            ));
        }
    };

    if !try_begin_workspace_mutation(host) {
        return host.write_workspace_notice(SemanticNotice::new(
            "workspace",
            NoticeTone::Neutral,
            "Workspace changes are unavailable until the active and queued work finishes.",
        ));
    }

    let result = match action {
        None => {
            let refresh = host.refresh_workspace_access().await;
            host.release_turn_start_hold();
            if let Err(reason) = refresh {
                return host.write_workspace_notice(SemanticNotice::new(
                    "workspace",
                    NoticeTone::Error,
                    format!("Workspace refresh rejected: {reason}"),
                ));
            }
            return write_workspace_snapshot(host, None);
        }
        Some(action) => host.execute_workspace_action(action).await,
    };
    host.release_turn_start_hold();

    match result {
        Ok(WorkspaceCommandResult::Applied { access, mutation }) => {
            host.install_workspace_access(access);
            write_workspace_snapshot(host, Some(&mutation))
        }
        Ok(WorkspaceCommandResult::Intended(access)) => {
            host.install_workspace_access(access);
            host.write_workspace_notice(SemanticNotice::new(
                "workspace",
                NoticeTone::Warning,
                "Workspace settings durability is uncertain; reloaded settings match the requested update.",
            ))
        }
        Ok(WorkspaceCommandResult::Previous(access)) => {
            host.install_workspace_access(access);
            host.write_workspace_notice(SemanticNotice::new(
                "workspace",
                NoticeTone::Warning,
                "Workspace settings durability is uncertain; reloaded settings match the previous state, so the update is not active.",
            ))
        }
        Ok(WorkspaceCommandResult::Unconfirmed) => host.write_workspace_notice(
            SemanticNotice::new(
                "workspace",
                NoticeTone::Warning,
                "Workspace settings durability is uncertain; reloaded settings match neither the requested nor previous state, so runtime access is unchanged.",
            ),
        ),
        Err(failure) => {
            let prefix = match failure.phase {
                FailurePhase::Stage => "Workspace update rejected",
                FailurePhase::Commit => "Workspace settings were not changed",
                FailurePhase::Reconcile => {
                    "Workspace settings are uncertain and could not be reloaded"
                }
            };
            host.write_workspace_notice(SemanticNotice::new(
                "workspace",
                NoticeTone::Error,
                format!("{prefix}: {}", failure.reason),
            ))
        }
    }
}

/// Publishes the current workspace snapshot.
///
/// # Errors
///
/// Returns the host's notice error.
pub fn write_workspace_snapshot<H: WorkspaceCommandHost>(
    host: &mut H,
    mutation: Option<&Mutation>,
) -> Result<(), H::Error> {
    let body = host.render_workspace_snapshot(mutation);
    host.write_workspace_notice(SemanticNotice::new("workspace", NoticeTone::Neutral, body))
}

/// Attempts to prevent a prompt from starting while workspace state mutates.
#[must_use]
pub fn try_begin_workspace_mutation(host: &mut impl WorkspaceMutationHost) -> bool {
    if host.stream_active() || host.queued_prompt_review_active() {
        return false;
    }
    host.try_hold_turn_start()
}

/// Runs a workspace refresh only while turn admission is held.
pub fn refresh_workspace_availability_for_list<H>(host: &mut H, refresh: impl FnOnce(&mut H))
where
    H: WorkspaceMutationHost,
{
    if !try_begin_workspace_mutation(host) {
        return;
    }
    refresh(host);
    host.release_turn_start_hold();
}

/// Requests a resumable handoff before application exit.
pub fn request_resume_exit(host: &mut impl ResumeExitHost) {
    host.set_resume_handoff_intent(ResumeHandoffIntent::Requested);
    host.request_exit();
}

/// Parses the payload accepted by `/sound`.
#[must_use]
pub fn parse_sound_command(rest: &str) -> ParsedSoundCommand {
    let mut tokens = rest.split([' ', '\t']).filter(|token| !token.is_empty());
    let Some(first) = tokens.next() else {
        return ParsedSoundCommand::Toggle;
    };
    if tokens.next().is_some() {
        return ParsedSoundCommand::Invalid;
    }
    match first {
        "off" => ParsedSoundCommand::Set(SoundLevel::Off),
        "on" => ParsedSoundCommand::Set(SoundLevel::On),
        "max" => ParsedSoundCommand::Set(SoundLevel::Max),
        _ => ParsedSoundCommand::Invalid,
    }
}

/// Resolves a sound command against the current notification switches.
#[must_use]
pub fn notification_change(
    current_turn_end: bool,
    current_attention_required: bool,
    current_max: bool,
    command: ParsedSoundCommand,
) -> Option<NotificationChange> {
    let level = match command {
        ParsedSoundCommand::Toggle => {
            if current_turn_end {
                SoundLevel::Off
            } else {
                SoundLevel::On
            }
        }
        ParsedSoundCommand::Set(level) => level,
        ParsedSoundCommand::Invalid => return None,
    };
    let sound_on = level != SoundLevel::Off;
    let max = level == SoundLevel::Max;
    Some(NotificationChange {
        level,
        turn_end: sound_on,
        attention_required: sound_on,
        max,
        runtime_changed: sound_on != current_turn_end || sound_on != current_attention_required || max != current_max,
    })
}

/// Projects live application fields into the settings menu.
#[must_use]
pub fn settings_catalog_snapshot(state: &SettingsCatalogState) -> Snapshot {
    Snapshot {
        model: state.model.clone(),
        effort: state.effort.clone(),
        reasoning_efforts: state.reasoning_efforts.clone(),
        fast_mode: state.fast_mode,
        supports_fast_mode: state.supports_fast_mode,
        permission_mode: state.permission_mode,
        statusline_context: state.statusline_context,
        statusline_session: state.statusline_session,
        statusline_workspace: state.statusline_workspace,
        statusline_plan: state.statusline_plan,
        slash_menu_categories: state.slash_menu_categories,
        collapse_tool_calls: state.collapse_tool_calls,
        session_titles: state.session_titles,
        startup_scrollback: state.startup_scrollback,
        prompt_history: state.prompt_history,
        sound_level: state.sound_level,
    }
}

/// Applies a settings choice, preserving runtime-before-persistence ordering.
///
/// # Errors
///
/// Returns the host's notice, persistence, or delegated-command error.
pub fn apply_settings_catalog_change<H: SettingsCommandHost>(host: &mut H, change: Change) -> Result<(), H::Error> {
    match change {
        Change::StatuslineContext(enabled) => handle_statusline_command(host, StatuslineItem::Context, enabled),
        Change::StatuslineSession(enabled) => handle_statusline_command(host, StatuslineItem::Session, enabled),
        Change::StatuslineWorkspace(enabled) => handle_statusline_command(host, StatuslineItem::Workspace, enabled),
        Change::StatuslinePlan(enabled) => handle_statusline_command(host, StatuslineItem::Plan, enabled),
        Change::CollapseToolCalls(enabled) => {
            let changed = enabled != host.settings_state().collapse_tool_calls;
            host.settings_state_mut().collapse_tool_calls = enabled;
            if changed {
                host.request_transcript_render();
            }
            host.persist_user_preferences(
                "collapse tool calls",
                UserSettingsPatch {
                    collapse_tool_calls: Some(enabled),
                    ..UserSettingsPatch::default()
                },
                changed,
                true,
            )
        }
        Change::SlashMenuCategories(enabled) => {
            let changed = enabled != host.settings_state().slash_menu_categories;
            host.settings_state_mut().slash_menu_categories = enabled;
            if changed {
                host.request_footer_render();
            }
            host.persist_user_preferences(
                "slash menu categories",
                UserSettingsPatch {
                    slash_menu_categories: Some(enabled),
                    ..UserSettingsPatch::default()
                },
                changed,
                true,
            )
        }
        Change::SessionTitles(enabled) => {
            let changed = enabled != host.settings_state().session_titles;
            host.settings_state_mut().session_titles = enabled;
            host.persist_user_preferences(
                "session titles",
                UserSettingsPatch {
                    session_titles: Some(enabled),
                    ..UserSettingsPatch::default()
                },
                changed,
                true,
            )
        }
        Change::SoundLevel(level) => handle_notifications_command(host, level),
        delegated @ (Change::Model(_)
        | Change::Effort(_)
        | Change::FastMode(_)
        | Change::PermissionMode(_)
        | Change::StartupScrollback(_)
        | Change::PromptHistory(_)) => host.apply_delegated_settings_change(delegated),
    }
}

/// Applies a menu choice without routine save notices, then redraws the footer.
///
/// # Errors
///
/// Returns the host's notice, persistence, or delegated-command error.
pub fn apply_settings_catalog_menu_change<H: SettingsCommandHost>(
    host: &mut H,
    change: Change,
) -> Result<(), H::Error> {
    match change {
        Change::StatuslineContext(enabled) => {
            apply_statusline_menu_change(host, StatuslineItem::Context, enabled)?;
        }
        Change::StatuslineSession(enabled) => {
            apply_statusline_menu_change(host, StatuslineItem::Session, enabled)?;
        }
        Change::StatuslineWorkspace(enabled) => {
            apply_statusline_menu_change(host, StatuslineItem::Workspace, enabled)?;
        }
        Change::StatuslinePlan(enabled) => {
            apply_statusline_menu_change(host, StatuslineItem::Plan, enabled)?;
        }
        other => apply_settings_catalog_change(host, other)?,
    }
    host.request_footer_render();
    Ok(())
}

/// Applies and persists one statusline visibility choice.
///
/// # Errors
///
/// Returns the host's persistence or notice error.
pub fn handle_statusline_command<H: SettingsCommandHost>(
    host: &mut H,
    item: StatuslineItem,
    enabled: bool,
) -> Result<(), H::Error> {
    let changed = set_statusline(host.settings_state_mut(), item, enabled);
    host.persist_user_preferences(
        "statusline",
        UserSettingsPatch {
            statusline_item: Some(StatuslineItemPatch { item, enabled }),
            ..UserSettingsPatch::default()
        },
        changed,
        true,
    )?;
    host.write_settings_notice(SemanticNotice::new(
        "statusline",
        NoticeTone::Neutral,
        format!("{}: {}", item.label(), on_off(enabled)),
    ))
}

/// Applies and persists a notification level.
///
/// # Errors
///
/// Returns the host's persistence or notice error.
pub fn handle_notifications_command<H: SettingsCommandHost>(host: &mut H, level: SoundLevel) -> Result<(), H::Error> {
    let current = host.settings_state().sound_level;
    let sound_on = level != SoundLevel::Off;
    let max = level == SoundLevel::Max;
    host.settings_state_mut().sound_level = level;
    host.persist_user_preferences(
        "sound",
        UserSettingsPatch {
            notification_turn_end: Some(sound_on),
            notification_attention_required: Some(sound_on),
            notification_max: Some(max),
            ..UserSettingsPatch::default()
        },
        current != level,
        false,
    )?;
    host.write_settings_notice(SemanticNotice::new("sound", NoticeTone::Neutral, level.label()))
}

/// Whether a statusline change should announce itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatuslineFeedback {
    /// Persist and publish the usual on/off notice.
    Announce,
    /// Persist without the routine saved notice.
    Silent,
}

/// Parses one statusline item name from `/statusline`.
#[must_use]
pub fn parse_statusline_item(raw: &str) -> Option<StatuslineItem> {
    let trimmed = trim_horizontal(raw);
    match trimmed {
        "context" => Some(StatuslineItem::Context),
        "session" => Some(StatuslineItem::Session),
        "workspace" => Some(StatuslineItem::Workspace),
        "plan" => Some(StatuslineItem::Plan),
        _ => None,
    }
}

/// Maps a settings-catalog entry to the statusline item it controls.
#[must_use]
pub const fn statusline_item_for_setting(setting: SettingId) -> Option<StatuslineItem> {
    match setting {
        SettingId::StatuslineContext => Some(StatuslineItem::Context),
        SettingId::StatuslineSession => Some(StatuslineItem::Session),
        SettingId::StatuslineWorkspace => Some(StatuslineItem::Workspace),
        SettingId::StatuslinePlan => Some(StatuslineItem::Plan),
        _ => None,
    }
}

/// Reads whether one statusline item is currently shown.
#[must_use]
pub fn statusline_item_enabled(state: &SettingsCatalogState, item: StatuslineItem) -> bool {
    match item {
        StatuslineItem::Context => state.statusline_context,
        StatuslineItem::Session => state.statusline_session,
        StatuslineItem::Workspace => state.statusline_workspace,
        StatuslineItem::Plan => state.statusline_plan,
    }
}

/// Writes one statusline item and returns whether live state changed.
#[must_use]
pub fn assign_statusline_item(state: &mut SettingsCatalogState, item: StatuslineItem, enabled: bool) -> bool {
    set_statusline(state, item, enabled)
}

/// Applies and persists one statusline visibility choice.
///
/// # Errors
///
/// Returns the host's persistence or notice error.
pub fn apply_statusline_item<H: SettingsCommandHost>(
    host: &mut H,
    item: StatuslineItem,
    enabled: bool,
    feedback: StatuslineFeedback,
) -> Result<(), H::Error> {
    match feedback {
        StatuslineFeedback::Announce => handle_statusline_command(host, item, enabled),
        StatuslineFeedback::Silent => apply_statusline_menu_change(host, item, enabled),
    }
}

/// Toggles one statusline item from a `/statusline` slash payload.
///
/// # Errors
///
/// Returns the host's persistence or notice error.
pub fn handle_statusline_slash_command<H: SettingsCommandHost>(host: &mut H, rest: &str) -> Result<(), H::Error> {
    let Some(item) = parse_statusline_item(rest) else {
        return host.write_settings_notice(SemanticNotice::new(
            "",
            NoticeTone::Error,
            "usage: /statusline [context|session|workspace|plan]",
        ));
    };
    apply_statusline_item(
        host,
        item,
        !statusline_item_enabled(host.settings_state(), item),
        StatuslineFeedback::Announce,
    )
}

/// Names a tool the way trace reports do, collapsing provider search aliases.
#[must_use]
pub fn trace_tool_display_name(tool_name: &str) -> &str {
    if is_provider_search_alias(tool_name) {
        "web_search"
    } else {
        tool_name
    }
}

const fn is_trace_tool_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn provider_search_alias_prefix_len(token: &str) -> Option<usize> {
    for end in 1..=token.len() {
        if !is_provider_search_alias(&token[..end]) {
            continue;
        }
        if end == token.len() || token.as_bytes()[end] == b'_' {
            return Some(end);
        }
    }
    None
}

/// Rewrites provider search aliases inside trace text as `web_search`.
#[must_use]
pub fn write_trace_text_neutralized(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = String::new();
    let mut scan_index = 0;
    let mut written_through = 0;
    while scan_index < bytes.len() {
        if !is_trace_tool_token_byte(bytes[scan_index]) {
            scan_index += 1;
            continue;
        }
        let token_start = scan_index;
        while scan_index < bytes.len() && is_trace_tool_token_byte(bytes[scan_index]) {
            scan_index += 1;
        }
        let Some(alias_len) = provider_search_alias_prefix_len(&text[token_start..scan_index]) else {
            continue;
        };
        output.push_str(&text[written_through..token_start]);
        output.push_str("web_search");
        written_through = token_start + alias_len;
    }
    output.push_str(&text[written_through..]);
    output
}

/// Formats observed and billed web-search counts independently.
#[must_use]
pub fn write_search_usage_summary(observed: u64, billed: u64) -> String {
    format!(
        "web_search_requests_total: {observed} (observed)\n\
         billable_web_search_calls: {billed} (billed)\n"
    )
}

/// One provider-executed search call retained for trace summaries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderToolCallSummary {
    /// Provider-assigned call identity.
    pub call_id: ToolCallId,
    /// Persisted result status, when one exists yet.
    pub status: Option<PersistedToolStatus>,
}

/// Finds the persisted result for one call inside a turn's execution memory.
#[must_use]
pub fn find_persisted_tool_result(turn: &HistoryTurn, call_id: &ToolCallId) -> Option<PersistedToolStatus> {
    let execution = turn.execution()?;
    for step in &execution.tool_steps {
        if let Some(result) = step.result_for(call_id) {
            return Some(result.status);
        }
    }
    None
}

/// Projects provider-executed search calls into the bounded output buffer.
#[must_use]
pub fn project_provider_tool_calls(history: &[HistoryTurn], output: &mut [ProviderToolCallSummary]) -> usize {
    if output.is_empty() {
        return 0;
    }

    let mut count = 0;
    for turn in history {
        let Some(execution) = turn.execution() else {
            continue;
        };
        for step in &execution.tool_steps {
            for call in &step.tool_calls {
                if !matches!(call.provenance, Provenance::ProviderExecuted { .. })
                    || !is_provider_search_alias(call.name.as_str())
                {
                    continue;
                }
                let summary = ProviderToolCallSummary {
                    call_id: call.id.clone(),
                    status: step.result_for(&call.id).map(|result| result.status),
                };
                if count < output.len() {
                    output[count] = summary;
                    count += 1;
                } else {
                    let tail = output.len() - 1;
                    for index in 0..tail {
                        output[index] = output[index + 1].clone();
                    }
                    output[tail] = summary;
                }
            }
        }
    }
    count
}

/// Labels one provider tool result for compact trace output.
#[must_use]
pub const fn provider_tool_status_label(status: Option<PersistedToolStatus>) -> &'static str {
    match status {
        Some(PersistedToolStatus::Success) => "ok",
        Some(PersistedToolStatus::Failure | PersistedToolStatus::Denied) => "err",
        None => "pending",
    }
}

/// Whether an MCP reload finished healthy enough to announce success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpReloadHealth {
    /// Every required server is available.
    Ready,
    /// Some servers are unavailable or blocked startup.
    Degraded,
}

/// Facts needed to format an MCP reload notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McpPublishedReloadNotice<'names> {
    /// Startup health after reload.
    pub health: McpReloadHealth,
    /// Number of configured servers.
    pub configured_server_count: usize,
    /// Names of servers that remained unavailable after reload.
    pub unavailable_server_names: &'names [&'names str],
}

/// Formats the person-readable MCP reload notice.
#[must_use]
pub fn format_mcp_published_reload(notice: McpPublishedReloadNotice<'_>) -> String {
    if notice.health == McpReloadHealth::Ready {
        return if notice.configured_server_count == 0 {
            "MCP configuration reloaded. No servers are configured.".to_owned()
        } else {
            "MCP configuration reloaded successfully.".to_owned()
        };
    }

    if notice.unavailable_server_names.is_empty() {
        return "MCP configuration reloaded, but some servers are unavailable. Run /mcp list for details.".to_owned();
    }

    if notice.unavailable_server_names.len() == 1 {
        return format!(
            "MCP configuration reloaded, but server '{}' is unavailable. Run /mcp list for details.",
            notice.unavailable_server_names[0]
        );
    }

    let mut message = format!(
        "MCP configuration reloaded, but {} servers are unavailable: ",
        notice.unavailable_server_names.len()
    );
    for (index, name) in notice.unavailable_server_names.iter().enumerate() {
        if index > 0 {
            message.push_str(", ");
        }
        message.push('\'');
        message.push_str(name);
        message.push('\'');
    }
    message.push_str(". Run /mcp list for details.");
    message
}

/// Which MCP document carried the wrong issuer name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpIssuerMismatchSource {
    /// Authorization-server metadata.
    AuthorizationMetadata,
    /// The authorization redirect response.
    AuthorizationResponse,
}

/// Formats an MCP issuer mismatch for the interactive surface.
#[must_use]
pub fn format_mcp_issuer_mismatch(
    server_name: &str,
    source: McpIssuerMismatchSource,
    expected: &str,
    returned: &str,
) -> String {
    const ISSUER_ECHO_LIMIT: usize = 1024;
    let expected = json_quoted_issuer(expected, ISSUER_ECHO_LIMIT);
    let returned = json_quoted_issuer(returned, ISSUER_ECHO_LIMIT);
    match source {
        McpIssuerMismatchSource::AuthorizationMetadata => format!(
            "MCP authentication for '{server_name}' was rejected: expected issuer {expected} but metadata returned {returned}. Add \"oauth\":{{\"issuer\":{returned}}} to this server's entry in ~/.trogonai-agent/mcp.json and retry."
        ),
        McpIssuerMismatchSource::AuthorizationResponse => format!(
            "MCP authentication for '{server_name}' was rejected: expected issuer {expected} but the authorization response returned issuer {returned}. trogonai stopped before token exchange. Contact the MCP server provider; changing oauth.issuer is not a safe workaround."
        ),
    }
}

fn json_quoted_issuer(issuer: &str, limit: usize) -> String {
    let safe = TerminalSafe::encode(issuer.as_bytes(), limit);
    serde_json::to_string(safe.as_str()).expect("encoding a string as JSON cannot fail")
}

/// Copies the exact last assistant reply and returns its user-facing result.
#[must_use]
pub async fn copy_last_reply(clipboard: &dyn Clipboard, reply: Option<&str>) -> SemanticNotice {
    let Some(reply) = reply else {
        return SemanticNotice::new("clipboard", NoticeTone::Neutral, "No assistant reply to copy.");
    };
    match clipboard.copy(reply).await {
        Ok(()) => SemanticNotice::new("clipboard", NoticeTone::Neutral, "Copied to clipboard."),
        Err(_) => SemanticNotice::new("clipboard", NoticeTone::Error, "Failed to copy to clipboard."),
    }
}

/// Parses the exact values used by boolean settings.
#[must_use]
pub fn parse_on_off(value: &str) -> Option<bool> {
    match value {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// Whether an environment value enables a diagnostic switch.
#[must_use]
pub fn env_truthy(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        let trimmed = trim_ascii(raw);
        ["1", "true", "yes", "on"]
            .iter()
            .any(|candidate| trimmed.eq_ignore_ascii_case(candidate))
    })
}

/// Formats a boolean the way trace reports do.
#[must_use]
pub const fn bool_label(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

/// Selects the first non-empty, non-marker line for a compact result preview.
#[must_use]
pub fn first_useful_preview_line(text: &str) -> &str {
    for line in text.split('\n') {
        let trimmed = line.trim_matches([' ', '\t', '\r']);
        if !trimmed.is_empty() && trimmed != ":" {
            return trimmed;
        }
    }
    &text[..text.len().min(180)]
}

/// Removes ANSI CSI/OSC and simple two-byte escape sequences.
#[must_use]
pub fn strip_ansi_escapes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == 0x1b && index + 1 < bytes.len() {
            match bytes[index + 1] {
                b'[' => {
                    index += 2;
                    while index < bytes.len() {
                        let byte = bytes[index];
                        index += 1;
                        if (0x40..=0x7e).contains(&byte) {
                            break;
                        }
                    }
                }
                b']' => {
                    index += 2;
                    while index < bytes.len() {
                        if bytes[index] == 0x07 {
                            index += 1;
                            break;
                        }
                        if bytes[index] == 0x1b && index + 1 < bytes.len() && bytes[index + 1] == b'\\' {
                            index += 2;
                            break;
                        }
                        index += 1;
                    }
                }
                _ => index += 2,
            }
            continue;
        }
        if bytes[index] != b'\r' {
            output.push(bytes[index]);
        }
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

/// Whether a transcript line is decoration rather than useful report content.
#[must_use]
pub fn is_banner_noise_line(line: &str) -> bool {
    line.is_empty() || line.contains('░') || !line.as_bytes().iter().any(u8::is_ascii_alphanumeric)
}

/// Produces a masked timeline body from rendered transcript text.
#[must_use]
pub fn render_timeline_entry_body(text: &str) -> String {
    let stripped = strip_ansi_escapes(text);
    let mut output = String::new();
    for line in stripped.split('\n') {
        let trimmed = line.trim_end_matches([' ', '\t', '\r']);
        if trimmed.is_empty() || is_banner_noise_line(trimmed) {
            continue;
        }
        output.push_str("  ");
        let masked = trogonai_harness_text::mask_secrets(trimmed);
        output.push_str(masked.as_str());
        output.push('\n');
    }
    output
}

/// Produces a timeline body for the intentionally decorative thematic rule.
#[must_use]
pub fn render_thematic_rule_timeline_body(text: &str) -> String {
    format!(
        "  {}\n",
        strip_ansi_escapes(text).trim_end_matches([' ', '\t', '\r', '\n'])
    )
}

/// Truncates and masks one trace line within the byte cap.
#[must_use]
pub fn trace_line(line: &str) -> String {
    let masked = trogonai_harness_text::mask_secrets(line);
    if masked.as_str().len() <= TRACE_TRANSCRIPT_MAX_LINE_BYTES {
        return masked.into_string();
    }
    let end = trogonai_harness_text::boundary::backward_boundary(masked.as_str(), TRACE_TRANSCRIPT_MAX_LINE_BYTES);
    format!("{} ...", &masked.as_str()[..end])
}

/// Truncates and masks in-flight tool arguments for an interrupted turn.
#[must_use]
pub fn interrupted_tool_arguments(arguments: &str) -> String {
    let kept_len =
        trogonai_harness_text::boundary::backward_boundary(arguments, arguments.len().min(TRACE_TOOL_ARGS_MAX_BYTES));
    let kept = &arguments[..kept_len];
    let masked = trogonai_harness_text::mask_secrets(kept);
    if arguments.len() == kept.len() {
        return masked.into_string();
    }
    format!(
        "{}\n    ... (truncated, {} more bytes)",
        masked.as_str(),
        arguments.len() - kept.len()
    )
}

fn trim_horizontal(value: &str) -> &str {
    value.trim_matches([' ', '\t'])
}

fn trim_ascii(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\r', '\n'])
}

fn apply_statusline_menu_change<H: SettingsCommandHost>(
    host: &mut H,
    item: StatuslineItem,
    enabled: bool,
) -> Result<(), H::Error> {
    let changed = set_statusline(host.settings_state_mut(), item, enabled);
    host.persist_user_preferences(
        "statusline",
        UserSettingsPatch {
            statusline_item: Some(StatuslineItemPatch { item, enabled }),
            ..UserSettingsPatch::default()
        },
        changed,
        false,
    )
}

fn set_statusline(state: &mut SettingsCatalogState, item: StatuslineItem, enabled: bool) -> bool {
    let current = match item {
        StatuslineItem::Context => &mut state.statusline_context,
        StatuslineItem::Session => &mut state.statusline_session,
        StatuslineItem::Workspace => &mut state.statusline_workspace,
        StatuslineItem::Plan => &mut state.statusline_plan,
    };
    let changed = *current != enabled;
    *current = enabled;
    changed
}

const fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

#[cfg(test)]
mod tests;
