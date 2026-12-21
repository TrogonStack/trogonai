//! What the runtime noticed while reading a person's settings.

use std::fmt::Write as _;

use trogonai_harness_workspace::MAX_ADDITIONAL_DIRECTORIES;

mod constants;
use constants::WRITE_CANNOT_FAIL;

/// Which of a person's settings files a diagnostic is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigLayer {
    /// The person's own settings.
    User,
    /// The settings committed alongside the project.
    Project,
}

impl ConfigLayer {
    /// The name this layer is reported as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

impl std::fmt::Display for ConfigLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// What was wrong with a settings file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigDiagnosticCause {
    /// The file is not the JSON document it has to be.
    MalformedSettings,
    /// The file is larger than the runtime will read.
    SettingsTooLarge,
    /// The directory the runtime keeps its own state in cannot be trusted.
    DurablePathUnsafe,
    /// This system cannot keep the runtime's private state to the person who owns it.
    PrivateStatePermissionsUnsupported,
    /// The named model is not one the runtime can run on.
    InvalidModelId,
    /// A committed file stated something only a person may state.
    IgnoredProjectUserOnlySetting,
    /// The file still holds preferences nested per workspace.
    LegacyWorkspacePreferences,
    /// An earlier copy of the file is still on disk to recover from.
    ManualBackupAvailable,
    /// The file still turns on a way of loading skills that no longer exists.
    RetiredSkillMatchFuzzy,
    /// The stated context limits are not limits the runtime can apply.
    InvalidContextLimits,
    /// The stated extra directories are not ones a session can be given.
    InvalidAdditionalDirectories,
    /// The stated directories symlinked skills may resolve into are not plain absolute directories.
    InvalidSkillSymlinkAuthorities,
}

impl ConfigDiagnosticCause {
    /// The name this cause is reported as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MalformedSettings => "malformed_settings",
            Self::SettingsTooLarge => "settings_too_large",
            Self::DurablePathUnsafe => "durable_path_unsafe",
            Self::PrivateStatePermissionsUnsupported => "private_state_permissions_unsupported",
            Self::InvalidModelId => "invalid_model_id",
            Self::IgnoredProjectUserOnlySetting => "ignored_project_user_only_setting",
            Self::LegacyWorkspacePreferences => "legacy_workspace_preferences",
            Self::ManualBackupAvailable => "manual_backup_available",
            Self::RetiredSkillMatchFuzzy => "retired_skill_match_fuzzy",
            Self::InvalidContextLimits => "invalid_context_limits",
            Self::InvalidAdditionalDirectories => "invalid_additional_directories",
            Self::InvalidSkillSymlinkAuthorities => "invalid_skill_symlink_authorities",
        }
    }

    /// What a person should do about it, where knowing the cause is not enough.
    ///
    /// Only causes a person can act on carry one. The rest either
    /// say everything in their name or are answered by the recovery path.
    #[must_use]
    pub const fn advice(self) -> Option<&'static str> {
        match self {
            Self::RetiredSkillMatchFuzzy => {
                Some("remove skill_match_fuzzy; skills now load only through explicit invocation or the skill tool")
            }
            Self::InvalidContextLimits => {
                Some("context_limits keys must be documented limit names with a non-negative integer or \"off\" value")
            }
            Self::InvalidSkillSymlinkAuthorities => Some(
                "skill_symlink_authorities must be an array of at most 32 absolute directory paths without .. components",
            ),
            _ => None,
        }
    }
}

impl std::fmt::Display for ConfigDiagnosticCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Something the runtime noticed about a settings file, kept rather than raised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigDiagnostic {
    /// The file this is about.
    layer: ConfigLayer,
    /// What was wrong with it.
    cause: ConfigDiagnosticCause,
    /// The key that was wrong, where one key was.
    setting_key: Option<String>,
    /// Where a copy the runtime can still read was left, where one was.
    recovery_path: Option<String>,
}

impl ConfigDiagnostic {
    /// Something noticed about a settings file.
    #[must_use]
    pub const fn new(layer: ConfigLayer, cause: ConfigDiagnosticCause) -> Self {
        Self {
            layer,
            cause,
            setting_key: None,
            recovery_path: None,
        }
    }

    /// Name the key this is about.
    #[must_use]
    pub fn about_key(mut self, key: impl Into<String>) -> Self {
        self.setting_key = Some(key.into());
        self
    }

    /// Name the copy this can be recovered from.
    #[must_use]
    pub fn recoverable_at(mut self, path: impl Into<String>) -> Self {
        self.recovery_path = Some(path.into());
        self
    }

    /// The file this is about.
    #[must_use]
    pub const fn layer(&self) -> ConfigLayer {
        self.layer
    }

    /// What was wrong with it.
    #[must_use]
    pub const fn cause(&self) -> ConfigDiagnosticCause {
        self.cause
    }

    /// The key that was wrong, where one key was.
    #[must_use]
    pub fn setting_key(&self) -> Option<&str> {
        self.setting_key.as_deref()
    }

    /// Where a copy the runtime can still read was left, where one was.
    #[must_use]
    pub fn recovery_path(&self) -> Option<&str> {
        self.recovery_path.as_deref()
    }

    /// Whether a starting session should say this out loud.
    ///
    /// Retired per-workspace preferences are the one thing it holds back: the
    /// settings still load, nothing about the session changes, and saying so
    /// on every start would be noise a person cannot act on from there.
    #[must_use]
    pub fn reports_at_startup(&self) -> bool {
        self.cause != ConfigDiagnosticCause::LegacyWorkspacePreferences
    }

    /// Append everything known about this beyond its layer and cause.
    ///
    /// Written as trailing clauses so a caller can print the diagnostic
    /// however it likes and then hand the rest of what is known to this.
    pub fn write_metadata(&self, out: &mut String) {
        if let Some(key) = self.setting_key() {
            write!(out, "; key={key}").expect(WRITE_CANNOT_FAIL);
        }
        if let Some(path) = self.recovery_path() {
            write!(out, "; recovery={path}").expect(WRITE_CANNOT_FAIL);
        }
        if let Some(advice) = self.cause.advice() {
            write!(out, "; {advice}").expect(WRITE_CANNOT_FAIL);
        }
        if self.cause == ConfigDiagnosticCause::InvalidAdditionalDirectories {
            write!(
                out,
                "; additional_directories must be an array of at most {MAX_ADDITIONAL_DIRECTORIES} unique absolute directory paths for the current primary workspace",
            )
            .expect(WRITE_CANNOT_FAIL);
        }
    }

    /// Everything known about this beyond its layer and cause.
    #[must_use]
    pub fn metadata(&self) -> String {
        let mut out = String::new();
        self.write_metadata(&mut out);
        out
    }
}

#[cfg(test)]
mod tests;
