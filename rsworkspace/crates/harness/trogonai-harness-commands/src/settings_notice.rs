//! What a person is told when a command wrote to their own settings.

use std::fmt::Write as _;

use trogonai_harness_config::{
    CommitFailure, CommitOutcome, ConfigDiagnosticCause, ConfigLayer, ConfigSource, ConfigSources, DetailedSettings,
    LegacyCleanup, SourcedSetting, StatuslineItem, StoreError, UserSettingsPatch,
};
use trogonai_harness_types::notice::{NoticeTone, SemanticNotice};

mod constants;
use constants::{SAVED, WRITE_CANNOT_FAIL};

/// The name a failure is reported under.
///
/// Those identifiers travel through several crates that do not share an error type, so what
/// crosses the boundary is the reported name and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportedFailure(&'static str);

impl ReportedFailure {
    /// A failure reported under this name.
    #[must_use]
    pub const fn named(name: &'static str) -> Self {
        Self(name)
    }

    /// The name it is reported under.
    #[must_use]
    pub const fn name(self) -> &'static str {
        self.0
    }
}

impl std::fmt::Display for ReportedFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// Why the runtime cannot say which file will decide a setting from now on.
///
/// A settings file the runtime just wrote to and cannot read back is the one case where
/// reporting the save alone would mislead: the change is on disk, and what a
/// fresh session makes of it is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionFailure {
    /// The file no longer holds settings the runtime can read.
    InvalidSettingsFormat,
    /// The file is larger than the runtime reads.
    SettingsPrimaryTooLarge,
    /// The directory the runtime keeps its own state in cannot be trusted.
    DurablePathUnsafe,
    /// This host cannot keep the runtime's private state to the person who owns it.
    PrivateStatePermissionsUnsupported,
    /// The file names a model the runtime cannot run on.
    InvalidModelValue,
}

impl ResolutionFailure {
    /// The name this is reported under.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::InvalidSettingsFormat => "InvalidSettingsFormat",
            Self::SettingsPrimaryTooLarge => "SettingsPrimaryTooLarge",
            Self::DurablePathUnsafe => "DurablePathUnsafe",
            Self::PrivateStatePermissionsUnsupported => "PrivateStatePermissionsUnsupported",
            Self::InvalidModelValue => "InvalidModelValue",
        }
    }
}

impl From<ResolutionFailure> for ReportedFailure {
    fn from(failure: ResolutionFailure) -> Self {
        Self::named(failure.name())
    }
}

/// Whether the routine "saved" line is worth saying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitAnnouncement {
    /// Nobody else is saying it, so say it.
    Saved,
    /// The caller announces the new state itself, so only warnings are worth a
    /// line.
    OnlyWarnings,
}

/// Whether a change that was not saved is in force for this process anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeChange {
    /// This session is already running with it.
    Applied,
    /// Nothing about this session changed either.
    NotApplied,
}

impl RuntimeChange {
    const fn prefix(self) -> &'static str {
        match self {
            Self::Applied => "active for this process but ",
            Self::NotApplied => "",
        }
    }
}

/// What telling a person their settings were saved came to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum CommitReport {
    /// The runtime read the settings back and can say what decides them from now on.
    Resolved {
        /// What to say, where anything is worth saying.
        notice: Option<SemanticNotice>,
        /// Which file decides each setting from now on.
        sources: ConfigSources,
    },
    /// The runtime could not read them back, and said so.
    SourcesUnknown {
        /// What to say.
        notice: SemanticNotice,
        /// Why the runtime could not tell, for the caller that keeps a trace.
        failure: ReportedFailure,
    },
}

impl CommitReport {
    /// Which file decides each setting from now on, where the runtime could tell.
    #[must_use]
    pub const fn sources(&self) -> Option<ConfigSources> {
        match self {
            Self::Resolved { sources, .. } => Some(*sources),
            Self::SourcesUnknown { .. } => None,
        }
    }

    /// What to say, where anything is worth saying.
    #[must_use]
    pub fn notice(&self) -> Option<&SemanticNotice> {
        match self {
            Self::Resolved { notice, .. } => notice.as_ref(),
            Self::SourcesUnknown { notice, .. } => Some(notice),
        }
    }

    /// Takes what there is to say.
    #[must_use]
    pub fn into_notice(self) -> Option<SemanticNotice> {
        match self {
            Self::Resolved { notice, .. } => notice,
            Self::SourcesUnknown { notice, .. } => Some(notice),
        }
    }
}

/// What a change to a person's own settings is worth saying about it.
///
/// The `detailed` settings are the ones read back after the write. A caller
/// whose read failed outright has nothing to pass here and calls
/// [`user_settings_commit_unknown_source_notice`] with the name of what went
/// wrong instead.
#[must_use]
pub fn user_settings_commit_notice(
    label: &str,
    patch: &UserSettingsPatch,
    outcome: &CommitOutcome,
    session_error: Option<ReportedFailure>,
    announce: CommitAnnouncement,
    detailed: &DetailedSettings,
) -> CommitReport {
    if let Some(failure) = post_commit_resolution_error(detailed) {
        let failure = ReportedFailure::from(failure);
        return CommitReport::SourcesUnknown {
            notice: user_settings_commit_unknown_source_notice(label, outcome, session_error, failure),
            failure,
        };
    }

    let mut body = String::from(SAVED);
    append_shadowed_user_sources(&mut body, patch, &detailed.sources);
    append_commit_cleanup(&mut body, outcome);
    append_session_error(&mut body, session_error);

    let worth_saying = announce == CommitAnnouncement::Saved || body != SAVED;
    CommitReport::Resolved {
        notice: worth_saying.then(|| SemanticNotice::new(label, NoticeTone::Neutral, body)),
        sources: detailed.sources,
    }
}

/// What to say when the change landed but the runtime cannot read the file back.
#[must_use]
pub fn user_settings_commit_unknown_source_notice(
    label: &str,
    outcome: &CommitOutcome,
    session_error: Option<ReportedFailure>,
    resolution_failure: ReportedFailure,
) -> SemanticNotice {
    let mut body = format!("{SAVED}; next-startup source unknown ({resolution_failure})");
    append_commit_cleanup(&mut body, outcome);
    append_session_error(&mut body, session_error);
    SemanticNotice::new(label, NoticeTone::Warning, body)
}

/// What to say when the change did not land.
#[must_use]
pub fn user_settings_failure_notice(label: &str, failure: &CommitFailure, runtime: RuntimeChange) -> SemanticNotice {
    let name = failure.error.name();
    let mut body = if matches!(failure.error, StoreError::CommitIndeterminate) {
        format!("user settings persistence uncertain (scope=user, error={name})")
    } else {
        format!("{}not saved to user settings ({name})", runtime.prefix())
    };
    append_legacy_cleanup(&mut body, &failure.cleanup);
    SemanticNotice::new(label, NoticeTone::Error, body)
}

/// What a read of the person's own settings found that leaves them unreadable.
///
/// Only the user layer answers this. A project file the runtime cannot read says nothing
/// about the file the change was just written to.
#[must_use]
pub fn post_commit_resolution_error(detailed: &DetailedSettings) -> Option<ResolutionFailure> {
    detailed
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.layer() == ConfigLayer::User)
        .find_map(|diagnostic| match diagnostic.cause() {
            ConfigDiagnosticCause::MalformedSettings
            | ConfigDiagnosticCause::RetiredSkillMatchFuzzy
            | ConfigDiagnosticCause::InvalidContextLimits
            | ConfigDiagnosticCause::InvalidAdditionalDirectories
            | ConfigDiagnosticCause::InvalidSkillSymlinkAuthorities => Some(ResolutionFailure::InvalidSettingsFormat),
            ConfigDiagnosticCause::SettingsTooLarge => Some(ResolutionFailure::SettingsPrimaryTooLarge),
            ConfigDiagnosticCause::DurablePathUnsafe => Some(ResolutionFailure::DurablePathUnsafe),
            ConfigDiagnosticCause::PrivateStatePermissionsUnsupported => {
                Some(ResolutionFailure::PrivateStatePermissionsUnsupported)
            }
            ConfigDiagnosticCause::InvalidModelId => Some(ResolutionFailure::InvalidModelValue),
            ConfigDiagnosticCause::IgnoredProjectUserOnlySetting
            | ConfigDiagnosticCause::LegacyWorkspacePreferences
            | ConfigDiagnosticCause::ManualBackupAvailable => None,
        })
}

/// The settings this change states, each with the ledger slot it is decided in.
fn stated_settings(patch: &UserSettingsPatch) -> [Option<(&'static str, SourcedSetting)>; 11] {
    [
        patch
            .model_preference
            .is_some()
            .then_some(("model", SourcedSetting::Model)),
        patch
            .permission_mode
            .is_some()
            .then_some(("permission_mode", SourcedSetting::PermissionMode)),
        patch.effort.is_some().then_some(("effort", SourcedSetting::Effort)),
        patch
            .fast_mode
            .is_some()
            .then_some(("fast_mode", SourcedSetting::FastMode)),
        patch
            .startup_scrollback
            .is_some()
            .then_some(("startup_scrollback", SourcedSetting::StartupScrollback)),
        patch
            .collapse_tool_calls
            .is_some()
            .then_some(("collapse_tool_calls", SourcedSetting::CollapseToolCalls)),
        patch
            .prompt_history_enabled
            .is_some()
            .then_some(("prompt_history", SourcedSetting::PromptHistory)),
        patch.statusline_item.and_then(|patched| match patched.item {
            StatuslineItem::Context => Some(("statusLine.context", SourcedSetting::StatuslineContext)),
            StatuslineItem::Session => Some(("statusLine.session", SourcedSetting::StatuslineSession)),
            StatuslineItem::Workspace | StatuslineItem::Plan => None,
        }),
        patch
            .notification_turn_end
            .is_some()
            .then_some(("notifications.turn_end", SourcedSetting::NotificationTurnEnd)),
        patch.notification_attention_required.is_some().then_some((
            "notifications.attention_required",
            SourcedSetting::NotificationAttentionRequired,
        )),
        patch
            .notification_max
            .is_some()
            .then_some(("notifications.max", SourcedSetting::NotificationMax)),
    ]
}

fn append_shadowed_user_sources(out: &mut String, patch: &UserSettingsPatch, sources: &ConfigSources) {
    let mut wrote_header = false;
    for (field, setting) in stated_settings(patch).into_iter().flatten() {
        let source = sources.of(setting);
        if source == ConfigSource::UserGlobal {
            continue;
        }
        if wrote_header {
            out.push_str(", ");
        } else {
            out.push_str("; fresh sessions here use higher-precedence ");
            wrote_header = true;
        }
        write!(out, "{field}={source}").expect(WRITE_CANNOT_FAIL);
    }
}

fn append_commit_cleanup(out: &mut String, outcome: &CommitOutcome) {
    match outcome {
        CommitOutcome::Unchanged => {}
        CommitOutcome::Committed(committed) => append_legacy_cleanup(out, &committed.cleanup),
    }
}

fn append_legacy_cleanup(out: &mut String, cleanup: &LegacyCleanup) {
    if cleanup.fields_removed > 0 {
        write!(
            out,
            "; normalized {} legacy value{} across {} workspace{}",
            cleanup.fields_removed,
            plural(cleanup.fields_removed),
            cleanup.workspaces_changed,
            plural(cleanup.workspaces_changed),
        )
        .expect(WRITE_CANNOT_FAIL);
    }
    for path in &cleanup.recovery_paths {
        write!(out, "; recovery={}", path.display()).expect(WRITE_CANNOT_FAIL);
    }
}

fn append_session_error(out: &mut String, session_error: Option<ReportedFailure>) {
    if let Some(error) = session_error {
        write!(out, "; current-session recovery degraded ({error})").expect(WRITE_CANNOT_FAIL);
    }
}

const fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests;
