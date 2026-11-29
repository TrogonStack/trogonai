//! Where a setting's value came from.

use serde_json::Value;
use trogonai_harness_types::{NameKey, ProviderId};

use crate::diagnostics::{ConfigDiagnostic, ConfigDiagnosticCause, ConfigLayer};
use crate::model_preferences::{MAX_PREFERENCES, TooManyModelPreferencesError};

mod constants;
use constants::{LEGACY_WORKSPACE_KEYS, PROFILE_ONLY_KEYS};

/// Which layer last stated each provider's model preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderModelSources {
    entries: [Option<ModelSourceEntry>; MAX_PREFERENCES],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ModelSourceEntry {
    provider: NameKey,
    source: ConfigSource,
}

impl Default for ProviderModelSources {
    fn default() -> Self {
        Self {
            entries: [None; MAX_PREFERENCES],
        }
    }
}

impl ProviderModelSources {
    /// What layer last stated the model for `provider`.
    #[must_use]
    pub fn get(&self, provider: NameKey) -> ConfigSource {
        for entry in self.entries {
            if let Some(entry) = entry
                && entry.provider.eql_name(provider.label())
            {
                return entry.source;
            }
        }
        ConfigSource::CompiledDefault
    }

    /// What layer last stated the model for a built-in or configured provider.
    #[must_use]
    pub fn get_provider(&self, provider: ProviderId) -> ConfigSource {
        self.get(NameKey::from_provider(provider))
    }

    /// Records which layer stated the model for `provider`, dropping overflow silently.
    pub fn set(&mut self, provider: NameKey, source: ConfigSource) {
        let _ = self.try_set(provider, source);
    }

    fn try_set(&mut self, provider: NameKey, source: ConfigSource) -> Result<(), TooManyModelPreferencesError> {
        for entry in &mut self.entries {
            if let Some(entry) = entry {
                if entry.provider.eql_name(provider.label()) {
                    entry.source = source;
                    return Ok(());
                }
            } else {
                *entry = Some(ModelSourceEntry { provider, source });
                return Ok(());
            }
        }
        Err(TooManyModelPreferencesError)
    }
}

/// Which file in the stack decided a setting.
///
/// Ordered from weakest to strongest, which is the order the merge applies
/// them in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConfigSource {
    /// Nobody stated it, so the runtime is using what it ships with.
    #[default]
    CompiledDefault,
    /// The person's own settings, for every workspace.
    UserGlobal,
    /// The settings committed alongside the project.
    Project,
    /// The person's own settings, for this workspace only.
    UserWorkspace,
    /// A flag on the command line, or something else this run decided.
    ProcessOverride,
}

impl ConfigSource {
    /// The name this source is reported as.
    ///
    /// Naming the five words once is what keeps the source in a `--json` document and the one
    /// in a status line the same word.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CompiledDefault => "compiled_default",
            Self::UserGlobal => "user_global",
            Self::Project => "project",
            Self::UserWorkspace => "user_workspace",
            Self::ProcessOverride => "process_override",
        }
    }
}

impl std::fmt::Display for ConfigSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// A setting whose deciding layer is remembered.
///
/// Not every setting is here, and this is deliberately not
/// [`SettingId`](crate::catalog::SettingId): that one is the list a person can
/// edit in the settings menu, and this is the list whose provenance the merge
/// keeps. They differ at both ends. The three notification toggles are merged
/// but not editable there, and the sound level is editable but has no merged
/// provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourcedSetting {
    /// The model new turns run on.
    Model,
    /// When the session asks before acting.
    PermissionMode,
    /// How hard the model thinks.
    Effort,
    /// Whether to ask the model for faster inference.
    FastMode,
    /// Premium latency opt-in.
    ServiceTier,
    /// Whether slash-command results are grouped.
    SlashMenuCategories,
    /// Whether a group of tool calls is shown as one summary.
    CollapseToolCalls,
    /// Whether terminal output is restored at startup.
    StartupScrollback,
    /// Whether accepted prompts are kept for history.
    PromptHistory,
    /// Whether the status line shows context usage.
    StatuslineContext,
    /// Whether the status line shows the session title.
    StatuslineSession,
    /// Whether the runtime names a session from its first prompt.
    SessionTitles,
    /// Whether a finished turn is announced.
    NotificationTurnEnd,
    /// Whether a turn waiting on the person is announced.
    NotificationAttentionRequired,
    /// Whether a session at its limits is announced.
    NotificationMax,
}

impl SourcedSetting {
    /// Every setting whose deciding layer is remembered.
    pub const ALL: [Self; 15] = [
        Self::Model,
        Self::PermissionMode,
        Self::Effort,
        Self::FastMode,
        Self::ServiceTier,
        Self::SlashMenuCategories,
        Self::CollapseToolCalls,
        Self::StartupScrollback,
        Self::PromptHistory,
        Self::StatuslineContext,
        Self::StatuslineSession,
        Self::SessionTitles,
        Self::NotificationTurnEnd,
        Self::NotificationAttentionRequired,
        Self::NotificationMax,
    ];

    /// Where this setting sits in a ledger.
    const fn slot(self) -> usize {
        self as usize
    }
}

/// Which layer last stated each setting.
///
/// One ledger with a slot per setting says the same thing, and a setting added to the list
/// cannot be forgotten by the merge, because the merge no longer names them one at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigSources {
    sources: [ConfigSource; SourcedSetting::ALL.len()],
    model_sources: ProviderModelSources,
    provider_source: ConfigSource,
}

impl Default for ConfigSources {
    fn default() -> Self {
        Self {
            sources: [ConfigSource::CompiledDefault; SourcedSetting::ALL.len()],
            model_sources: ProviderModelSources::default(),
            provider_source: ConfigSource::CompiledDefault,
        }
    }
}

impl ConfigSources {
    /// A ledger in which nobody has stated anything.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Which layer decided this setting.
    #[must_use]
    pub const fn of(&self, setting: SourcedSetting) -> ConfigSource {
        self.sources[setting.slot()]
    }

    /// Record that this layer stated this setting.
    ///
    /// Later layers overwrite earlier ones, which is what makes the last
    /// writer the answer to "who decided this".
    pub const fn state(&mut self, setting: SourcedSetting, source: ConfigSource) {
        self.sources[setting.slot()] = source;
    }

    /// Record that this layer stated all of these settings.
    pub fn state_all(&mut self, settings: impl IntoIterator<Item = SourcedSetting>, source: ConfigSource) {
        for setting in settings {
            self.state(setting, source);
        }
    }

    /// Which layer decided this route's model.
    #[must_use]
    pub fn model_of(&self, provider: ProviderId) -> ConfigSource {
        self.model_sources.get_provider(provider)
    }

    /// Record that this layer stated this route's model.
    pub fn state_model(&mut self, provider: NameKey, source: ConfigSource) {
        self.model_sources.set(provider, source);
    }

    /// Record that this layer stated the active provider route.
    pub const fn state_provider(&mut self, source: ConfigSource) {
        self.provider_source = source;
    }
}

/// Whether this key is one only a person's own settings may state.
#[must_use]
pub fn is_profile_only_setting_key(key: &str) -> bool {
    PROFILE_ONLY_KEYS.contains(&key)
}

/// What a project's settings file said that runtime is going to ignore.
///
/// Reported rather than silently dropped: a person who put a model in a
/// committed file and does not see it take effect has no other way to learn
/// why.
#[must_use]
pub fn ignored_project_profile_settings(document: &Value) -> Vec<ConfigDiagnostic> {
    let Some(object) = document.as_object() else {
        return Vec::new();
    };
    object
        .keys()
        .filter(|key| is_profile_only_setting_key(key))
        // Read as workspace servers awaiting approval, not ignored.
        .filter(|key| *key != crate::language_servers::LANGUAGE_SERVERS_KEY)
        .map(|key| {
            ConfigDiagnostic::new(
                ConfigLayer::Project,
                ConfigDiagnosticCause::IgnoredProjectUserOnlySetting,
            )
            .about_key(key.clone())
        })
        .collect()
}

/// Whether this settings document still keeps per-workspace preferences.
///
/// The nesting under `workspaces` was retired, and a file that still has one
/// is a file whose preferences are no longer being read. Only a workspace that
/// actually states something counts: an empty entry left behind by an earlier
/// The runtime is not a preference anybody is missing.
#[must_use]
pub fn has_legacy_workspace_preferences(document: &Value) -> bool {
    let Some(workspaces) = document.get("workspaces").and_then(Value::as_object) else {
        return false;
    };
    workspaces.values().any(|workspace| {
        let Some(workspace) = workspace.as_object() else {
            return false;
        };
        if LEGACY_WORKSPACE_KEYS.iter().any(|key| workspace.contains_key(*key)) {
            return true;
        }
        if states_any(workspace.get("prompt_history"), &["enabled"]) {
            return true;
        }
        states_any(workspace.get("statusLine"), &["context", "session"])
            || states_any(workspace.get("status_line"), &["context", "session"])
    })
}

/// Whether this nested value is an object stating any of these keys.
fn states_any(value: Option<&Value>, keys: &[&str]) -> bool {
    let Some(object) = value.and_then(Value::as_object) else {
        return false;
    };
    keys.iter().any(|key| object.contains_key(*key))
}

#[cfg(test)]
mod tests;
