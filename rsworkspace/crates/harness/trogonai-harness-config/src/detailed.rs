//! The merge, kept together with what it noticed on the way.
//!
//! [`Settings`] answers what the runtime will do. This answers the questions a person
//! asks when the answer surprises them: which file decided this, what the runtime could
//! not read, and whose rules are in force. Gathering that while the layers are
//! being merged is the only time it is cheap, because afterwards the layers are
//! gone.
//!
//! Nothing here opens a file. The layers arrive as documents somebody else
//! read, which is what lets the whole merge be tested without a home directory
//! and what keeps this compiling for the browser.

use std::path::PathBuf;

use serde_json::{Map, Value};

use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_permissions::{PermissionRule, PermissionRuleSet};
use trogonai_harness_workspace::MAX_ADDITIONAL_DIRECTORIES;

use crate::context_limits::LimitSource;
use crate::diagnostics::{ConfigDiagnostic, ConfigDiagnosticCause, ConfigLayer};
use crate::layers::{
    ConfigSource, ConfigSources, SourcedSetting, has_legacy_workspace_preferences, ignored_project_profile_settings,
};
use crate::settings::Settings;
use crate::settings_parse::{SettingsLayer, SettingsReader};

/// Whose rules a layer's rules become.
///
/// A layer's rules are not merged into the layer below: the file that states
/// any rule states all of them, so what a person needs to be shown is which
/// file they are living under, not a pile with no owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleOrigin {
    /// A layer whose rules nobody is shown, because nobody may edit it here.
    Unattributed,
    /// A person's own settings.
    User,
    /// What a person set for this workspace alone.
    Local,
}

/// The rules each file states, kept apart so a person can be shown whose apply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionSourceViews {
    /// The rules a person's own settings state, if they state any.
    pub user: Option<PermissionRuleSet>,
    /// The rules this workspace states, if it states any.
    pub local: Option<PermissionRuleSet>,
}

impl PermissionSourceViews {
    /// Whether what this workspace states is standing in for the rest.
    ///
    /// It is the same fact twice: a workspace that states no rule at all does not shadow, and a
    /// workspace that states an empty set does, which is exactly what the option already says.
    #[must_use]
    pub const fn user_shadowed_by_local(&self) -> bool {
        self.local.is_some()
    }

    /// The rules in force.
    #[must_use]
    pub fn in_force(&self) -> Option<&PermissionRuleSet> {
        self.local.as_ref().or(self.user.as_ref())
    }
}

use trogonai_harness_workspace::CommittedDirectories;
pub use trogonai_harness_workspace::SavedDirectories;

/// What the caller made of the directories a workspace block saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedDirectoriesOutcome {
    /// The block saved none.
    Unstated,
    /// The block saved these.
    Resolved(SavedDirectories),
    /// The block saved directories the runtime cannot reach.
    Unusable,
}

/// Everything the merge arrived at, and everything it noticed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetailedSettings {
    /// What the runtime will do.
    pub settings: Settings,
    /// Temporary premium choice from the process environment.
    pub service_tier_override: Option<trogonai_harness_types::service_tier::ServiceTierPreference>,
    /// What the runtime could not read, in the order it stopped being able to.
    pub diagnostics: Vec<ConfigDiagnostic>,
    /// Which file decided each setting a person can ask about.
    pub sources: ConfigSources,
    /// Whose rules are in force.
    pub permission_sources: PermissionSourceViews,
    /// Whether the runtime may write a prompt back to the person's own settings.
    pub may_store_prompt_history: bool,
    /// The directories this session reaches beyond its workspace.
    pub additional_directories: Option<SavedDirectories>,
    /// Whether the person's rules could not be read, so every call is refused
    /// in their place.
    ///
    /// The refusal is an ordinary rule set, which a rule stated later in the
    /// run would widen. A caller adding rules of its own reads this to keep
    /// the refusal standing instead of mistaking it for a deliberate one.
    pub permission_rules_unreadable: bool,
}

impl DetailedSettings {
    /// Which file decided the model.
    ///
    /// Reading it back out is the same answer with nowhere for a second one to hide.
    #[must_use]
    pub fn model_source(&self) -> ConfigSource {
        self.sources.model_of(self.settings.active_provider())
    }

    /// What these settings say about the directories they saved.
    ///
    /// One entry the runtime cannot use makes the whole list unusable rather than the
    /// part of it that parsed, because a person who wrote three directories
    /// down and gets two of them has been given a session that is quietly not
    /// the one they configured.
    #[must_use]
    pub fn committed_directories(&self) -> CommittedDirectories {
        if self
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.cause() == ConfigDiagnosticCause::InvalidAdditionalDirectories)
        {
            return CommittedDirectories::Unusable;
        }
        CommittedDirectories::Saved(self.additional_directories.clone().unwrap_or_default())
    }

    /// Whether anything worth telling the person about happened.
    #[must_use]
    pub fn reports_at_startup(&self) -> bool {
        self.diagnostics.iter().any(ConfigDiagnostic::reports_at_startup)
    }
}

/// The merge, part way through.
///
/// Layers are laid on in order, weakest first, and each one is asked what it
/// states rather than told what to state. A layer the runtime cannot read does not stop
/// the merge: it becomes a diagnostic and the layers below it stand, because a
/// person whose project file has a typo in it should still get the settings
/// they set for themselves.
#[derive(Debug, Clone)]
pub struct DetailedLoad {
    /// What has been merged so far.
    settings: Settings,
    /// What has gone wrong so far.
    diagnostics: Vec<ConfigDiagnostic>,
    /// Which layer last stated each setting.
    sources: ConfigSources,
    /// Whose rules have been seen so far.
    permission_sources: PermissionSourceViews,
    /// Whether the person's own settings are still writable.
    may_store_prompt_history: bool,
    /// The directories a workspace block saved.
    additional_directories: Option<SavedDirectories>,
    /// Whether the rules in force are the refusal that stands in for unreadable ones.
    permission_rules_unreadable: bool,
}

impl Default for DetailedLoad {
    fn default() -> Self {
        Self::new()
    }
}

impl DetailedLoad {
    /// A merge nobody has stated anything to yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            settings: Settings::new(),
            diagnostics: Vec::new(),
            sources: ConfigSources::new(),
            permission_sources: PermissionSourceViews::default(),
            may_store_prompt_history: true,
            additional_directories: None,
            permission_rules_unreadable: false,
        }
    }

    /// Records something the caller noticed that this merge could not.
    ///
    /// Everything about opening the files happens outside this type, so an
    /// unreadable settings store or an oversized file is reported through here
    /// in the order it happened, alongside what the merge itself found.
    pub fn report(&mut self, diagnostic: ConfigDiagnostic) {
        self.diagnostics.push(diagnostic);
    }

    /// Records that the person's own settings cannot be written back to.
    ///
    /// A session that could not read a file will not overwrite it, so a prompt
    /// is not stored anywhere it would have to rewrite that file to store it.
    pub const fn user_settings_unwritable(&mut self) {
        self.may_store_prompt_history = false;
    }

    /// What a committed project file states.
    ///
    /// The keys a project file is not allowed to state are reported before the
    /// merge, because a person who checked one in wants to be told it is being
    /// ignored rather than left wondering why it did nothing.
    pub fn project_document(&mut self, document: &Value) {
        self.diagnostics.extend(ignored_project_profile_settings(document));
        let _ = self.merge_layer(
            document,
            SettingsLayer::Project,
            false,
            ConfigLayer::Project,
            ConfigSource::Project,
            RuleOrigin::Unattributed,
        );
    }

    /// What a person's own settings state, for every workspace.
    pub fn user_document(&mut self, document: &Value) -> Result<(), crate::settings_parse::SettingsParseError> {
        if document
            .as_object()
            .is_some_and(|root| root.contains_key("additional_directories"))
        {
            self.report(
                ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::InvalidAdditionalDirectories)
                    .about_key("additional_directories"),
            );
        }
        if has_legacy_workspace_preferences(document) {
            self.report(ConfigDiagnostic::new(
                ConfigLayer::User,
                ConfigDiagnosticCause::LegacyWorkspacePreferences,
            ));
        }
        self.merge_layer(
            document,
            SettingsLayer::Profile,
            false,
            ConfigLayer::User,
            ConfigSource::UserGlobal,
            RuleOrigin::User,
        )
    }

    /// What a person's own settings state for this workspace alone.
    ///
    /// The directories the block saved are handed in already resolved, because
    /// resolving a saved spelling means asking the filesystem what it points at
    /// now, and this merge does not ask anybody anything.
    pub fn user_workspace_document(&mut self, document: &Value, workspace_root: &str, saved: SavedDirectoriesOutcome) {
        let Some(workspaces) = document.get("workspaces") else {
            return;
        };
        let Some(workspaces) = workspaces.as_object() else {
            self.malformed_user_settings();
            return;
        };
        let Some(overrides) = workspaces.get(workspace_root) else {
            return;
        };
        if !overrides.is_object() {
            self.malformed_user_settings();
            return;
        }

        match saved {
            SavedDirectoriesOutcome::Unstated => {}
            SavedDirectoriesOutcome::Resolved(directories) => {
                self.additional_directories = Some(directories);
            }
            SavedDirectoriesOutcome::Unusable => self.report(
                ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::InvalidAdditionalDirectories)
                    .about_key("additional_directories"),
            ),
        }

        let _ = self.merge_layer(
            overrides,
            SettingsLayer::ProfileWorkspace,
            true,
            ConfigLayer::User,
            ConfigSource::UserWorkspace,
            RuleOrigin::Local,
        );
    }

    /// Records that this run was started on a model of its own.
    ///
    /// Nothing here reads it: what the run was started with is the caller's to
    /// know. Only the answer to "which file decided this" changes, and the
    /// honest answer is that no file did.
    pub fn model_set_for_this_run(&mut self) {
        self.sources.state_model(
            trogonai_harness_types::NameKey::from_provider(self.settings.active_provider()),
            ConfigSource::ProcessOverride,
        );
        self.sources.state(SourcedSetting::Model, ConfigSource::ProcessOverride);
    }

    /// Everything the merge arrived at.
    #[must_use]
    pub fn finish(self) -> DetailedSettings {
        DetailedSettings {
            service_tier_override: None,
            settings: self.settings,
            diagnostics: self.diagnostics,
            sources: self.sources,
            permission_sources: self.permission_sources,
            may_store_prompt_history: self.may_store_prompt_history,
            additional_directories: self.additional_directories,
            permission_rules_unreadable: self.permission_rules_unreadable,
        }
    }

    /// Lays one layer over everything under it.
    fn merge_layer(
        &mut self,
        document: &Value,
        settings_layer: SettingsLayer,
        tolerate_non_object_containers: bool,
        diagnostic_layer: ConfigLayer,
        source: ConfigSource,
        origin: RuleOrigin,
    ) -> Result<(), crate::settings_parse::SettingsParseError> {
        let parse_layer = if source == ConfigSource::UserWorkspace {
            SettingsLayer::ProfileWorkspace
        } else {
            settings_layer
        };
        let mut reader = SettingsReader::new(parse_layer);
        if tolerate_non_object_containers {
            reader = reader.tolerating_non_object_containers();
        }

        let mut incoming = match reader.read(document) {
            Ok(incoming) => incoming,
            Err(error) => {
                if diagnostic_layer == ConfigLayer::User
                    && let Some(object) = document.as_object()
                    && salvage_provider_routing(&mut self.settings, &mut self.sources, object, parse_layer, source)
                        .is_err()
                {
                    return Err(error);
                }
                if diagnostic_layer == ConfigLayer::User
                    && let Some(object) = document.as_object()
                {
                    self.salvage_permission_rules(object, parse_layer, source, origin);
                }
                if diagnostic_layer == ConfigLayer::User && error.cause() == ConfigDiagnosticCause::InvalidModelId {
                    self.may_store_prompt_history = false;
                }
                self.report(ConfigDiagnostic::new(diagnostic_layer, error.cause()));
                return Ok(());
            }
        };

        incoming.context_limits.retag(match source {
            ConfigSource::UserGlobal => LimitSource::UserGlobal,
            ConfigSource::UserWorkspace => LimitSource::UserWorkspace,
            _ => LimitSource::CompiledDefault,
        });
        if source == ConfigSource::UserWorkspace {
            incoming.update_channel = None;
        }

        incoming.state_sources(&mut self.sources, source);
        if let Some(rules) = incoming.permission_rules.clone() {
            self.state_rules(origin, rules);
        }
        self.settings.merge(incoming).map_err(|_| {
            crate::settings_parse::SettingsParseError::TooManyModelPreferences(
                crate::model_preferences::TooManyModelPreferencesError,
            )
        })?;
        Ok(())
    }

    /// Keeps the rules a person wrote when something else in their file is wrong.
    ///
    /// A file is applied whole or not at all, and a file that is not applied
    /// takes its deny rules with it, which turns a typo elsewhere into
    /// permission nobody gave. The rules are therefore read on their own, and
    /// rules that cannot be read deny everything: a policy the runtime cannot
    /// understand is not one it can honour.
    fn salvage_permission_rules(
        &mut self,
        root: &Map<String, Value>,
        layer: SettingsLayer,
        source: ConfigSource,
        origin: RuleOrigin,
    ) {
        let Some(permission) = root.get("permission") else {
            return;
        };
        let mut rules_only = Map::new();
        rules_only.insert("permission".to_owned(), permission.clone());
        let salvaged = match SettingsReader::new(layer).read(&Value::Object(rules_only)) {
            Ok(salvaged) => salvaged,
            Err(_) => {
                self.permission_rules_unreadable = true;
                Settings {
                    permission_rules: Some(deny_everything()),
                    ..Settings::new()
                }
            }
        };
        salvaged.state_sources(&mut self.sources, source);
        if let Some(rules) = salvaged.permission_rules.clone() {
            self.state_rules(origin, rules);
        }
        let _ = self.settings.merge(salvaged);
    }

    /// Keeps every call refused when the file that holds the rules cannot be read.
    pub fn deny_everything_until_rules_can_be_read(&mut self) {
        self.permission_rules_unreadable = true;
        let rules = deny_everything();
        self.state_rules(RuleOrigin::User, rules.clone());
        self.settings.permission_rules = Some(rules);
    }

    fn state_rules(&mut self, origin: RuleOrigin, rules: PermissionRuleSet) {
        match origin {
            RuleOrigin::Unattributed => {}
            RuleOrigin::User => self.permission_sources.user = Some(rules),
            RuleOrigin::Local => self.permission_sources.local = Some(rules),
        }
    }

    /// Reports the person's own settings as one the runtime could not read.
    fn malformed_user_settings(&mut self) {
        self.report(ConfigDiagnostic::new(
            ConfigLayer::User,
            ConfigDiagnosticCause::MalformedSettings,
        ));
    }
}

fn deny_everything() -> PermissionRuleSet {
    PermissionRuleSet::new(vec![PermissionRule::new("*", "*", PermissionAction::Deny)])
}

fn salvage_provider_routing(
    settings: &mut Settings,
    sources: &mut ConfigSources,
    value: &Map<String, Value>,
    layer: SettingsLayer,
    source: ConfigSource,
) -> Result<(), ()> {
    let mut routing_only = Map::new();
    for key in ["provider", "providers", "models"] {
        if let Some(field) = value.get(key) {
            routing_only.insert(key.to_owned(), field.clone());
        }
    }
    if routing_only.is_empty() {
        return Ok(());
    }

    let salvaged = SettingsReader::new(layer)
        .read(&Value::Object(routing_only))
        .map_err(|_| ())?;
    if salvaged.provider.is_none() && salvaged.providers.is_none() && salvaged.models.is_empty() {
        return Ok(());
    }

    salvaged.state_sources(sources, source);
    let Settings {
        providers,
        provider,
        models,
        ..
    } = salvaged;
    if let Some(providers) = providers {
        settings.providers = Some(providers);
    }
    if let Some(provider) = provider {
        settings.provider = Some(provider);
    }
    settings
        .merge(Settings {
            models,
            ..Settings::new()
        })
        .map_err(|_| ())?;
    Ok(())
}

/// Lays what a person set for one workspace over what they set for all of them.
///
/// # Errors
///
/// Returns whatever is wrong with the block, when there is a block to be wrong.
pub fn merge_workspace_overrides(
    target: &mut Settings,
    document: &Value,
    workspace_root: &str,
) -> Result<(), crate::settings_parse::SettingsParseError> {
    let Some(overrides) = document
        .get("workspaces")
        .and_then(|workspaces| workspaces.get(workspace_root))
        .filter(|overrides| overrides.is_object())
    else {
        return Ok(());
    };

    let mut incoming = SettingsReader::new(SettingsLayer::ProfileWorkspace)
        .tolerating_non_object_containers()
        .read(overrides)?;
    incoming.update_channel = None;
    incoming.context_limits.retag(LimitSource::UserWorkspace);
    target.merge(incoming)?;
    Ok(())
}

/// The directories a workspace block saved, before anything has resolved them.
///
/// # Errors
///
/// Returns [`InvalidDirectoriesError`] when the block does not hold a list of
/// distinct paths the runtime can reach, which a person is told about by key rather
/// than by having the rest of their settings refused.
pub fn read_saved_directories(value: &Value) -> Result<Vec<PathBuf>, InvalidDirectoriesError> {
    let listed = value.as_array().ok_or(InvalidDirectoriesError)?;
    if listed.len() > MAX_ADDITIONAL_DIRECTORIES {
        return Err(InvalidDirectoriesError);
    }

    let mut directories: Vec<PathBuf> = Vec::with_capacity(listed.len());
    for item in listed {
        let path = PathBuf::from(item.as_str().ok_or(InvalidDirectoriesError)?);
        if directories.contains(&path) {
            return Err(InvalidDirectoriesError);
        }
        directories.push(path);
    }
    Ok(directories)
}

/// The saved directories are not directories a session can be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("additional_directories holds at most {MAX_ADDITIONAL_DIRECTORIES} distinct directory paths")]
pub struct InvalidDirectoriesError;

#[cfg(test)]
mod tests;
