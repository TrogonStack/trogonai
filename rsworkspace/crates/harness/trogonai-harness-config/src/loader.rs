//! Opening the settings files and merging what they say.

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use trogonai_harness_host::{Environment, FileSystem, FsError};
use trogonai_harness_workspace::{DirectoryIdentities, WorkspaceAccess, WorkspaceRoot};

use crate::configured_provider::Registry;
use crate::context_limits::LimitSource;
use crate::detailed::{
    DetailedLoad, DetailedSettings, SavedDirectories, SavedDirectoriesOutcome, merge_workspace_overrides,
    read_saved_directories,
};
use crate::diagnostics::{ConfigDiagnostic, ConfigDiagnosticCause, ConfigLayer};
use crate::paths::ConfigPaths;
use crate::settings::{
    ProviderResolveError, Settings, apply_process_provider_override, apply_provider_routing_env_override,
    apply_review_model_env_override, provider_env_override, resolve_provider_selection,
};
use crate::settings_parse::{SettingsLayer, SettingsParseError, SettingsReader};
use crate::settings_store::{PrimaryLoad, Store, StoreError};
use crate::settings_validation::MAX_SETTINGS_BYTES;
use crate::startup_status::{StartupStatusReader, StartupStatusSettings};

/// Why the settings for a run could not be worked out.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// Invalid premium latency override cannot authorize paid serving.
    #[error("TROGONAI_AGENT_ULTRAFAST must be a boolean value")]
    InvalidServiceTierOverride,
    /// A settings file could not be read at all.
    #[error(transparent)]
    Read(#[from] FsError),
    /// The person's profile could not be read.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A settings file is longer than any settings file the runtime writes.
    #[error("a settings file holds at most {MAX_SETTINGS_BYTES} bytes")]
    TooLarge,
    /// The person's settings file is there and is not settings.
    #[error("the settings file is not a settings file")]
    InvalidFormat,
    /// A settings file says something the runtime cannot act on.
    #[error(transparent)]
    Parse(#[from] SettingsParseError),
    /// Configured provider selection could not be resolved.
    #[error(transparent)]
    Provider(#[from] ProviderResolveError),
}

/// Reads the settings one run is configured by.
///
/// The person's own settings are read only when a caller hands over a store
/// open on their profile. A run with no profile to read is not a failure: the
/// workspace's own file still configures it, which is what a session in a
/// container with no home directory gets.
pub struct SettingsLoader<'a> {
    /// Which files this run reads.
    paths: &'a ConfigPaths,
    /// Where the workspace's own file is read from.
    files: Arc<dyn FileSystem>,
    /// The person's profile, when this run has one to read.
    profile: Option<&'a Store>,
}

impl<'a> SettingsLoader<'a> {
    /// Reads the workspace's own settings and nothing else.
    #[must_use]
    pub fn new(paths: &'a ConfigPaths, files: Arc<dyn FileSystem>) -> Self {
        Self {
            paths,
            files,
            profile: None,
        }
    }

    /// Also reads the person's own settings, out of this store.
    #[must_use]
    pub fn reading_profile(mut self, profile: &'a Store) -> Self {
        self.profile = Some(profile);
        self
    }

    /// Every setting the files in force state, strongest last.
    ///
    /// # Errors
    ///
    /// [`LoadError`] when a file is there and cannot be read. A file that is
    /// not there states nothing and is not an error, because most people have
    /// neither of the two.
    pub async fn merged(&self, environment: &dyn Environment) -> Result<Settings, LoadError> {
        let mut settings = Settings::new();

        let Some(text) = self.profile_document().await? else {
            self.lay_on_workspace_file(&mut settings).await?;
            apply_review_model_env_override(&mut settings, environment);
            apply_provider_routing_env_override(&mut settings, environment);
            resolve_provider_selection(&mut settings, environment)?;
            return Ok(settings);
        };
        let document: serde_json::Value = serde_json::from_str(&text).map_err(|_| SettingsParseError::NotJson)?;
        if !document.is_object() {
            return Err(SettingsParseError::NotAnObject.into());
        }

        self.lay_on_workspace_file(&mut settings).await?;

        let mut stated = SettingsReader::new(SettingsLayer::Profile).read(&document)?;
        stated.context_limits.retag(LimitSource::UserGlobal);
        settings
            .merge(stated)
            .map_err(SettingsParseError::TooManyModelPreferences)?;

        if let Some(root) = self.paths.workspace_root().to_str() {
            merge_workspace_overrides(&mut settings, &document, root)?;
        }

        apply_review_model_env_override(&mut settings, environment);
        apply_provider_routing_env_override(&mut settings, environment);
        resolve_provider_selection(&mut settings, environment)?;
        Ok(settings)
    }

    /// Loads settings with per-field layer provenance for status surfaces.
    pub async fn detailed(&self, environment: &dyn Environment) -> Result<DetailedSettings, LoadError> {
        let mut load = DetailedLoad::new();
        if self.profile.is_none() {
            load.user_settings_unwritable();
        }

        let user = self.detailed_user_document(&mut load).await;
        self.lay_on_project_document(&mut load).await;

        if let Some(document) = user {
            load.user_document(&document)?;
            let saved = self.saved_directories(&document).await;
            if let Some(root) = self.paths.workspace_root().to_str() {
                load.user_workspace_document(&document, root, saved);
            }
        }

        let mut detailed = load.finish();
        detailed.service_tier_override = environment
            .var("TROGONAI_AGENT_ULTRAFAST")
            .map(|raw| {
                trogonai_harness_types::service_tier::ServiceTierPreference::parse_override(&raw)
                    .ok_or(LoadError::InvalidServiceTierOverride)
            })
            .transpose()?;
        apply_review_model_env_override(&mut detailed.settings, environment);
        apply_provider_routing_env_override(&mut detailed.settings, environment);
        resolve_provider_selection(&mut detailed.settings, environment)?;
        if provider_env_override(environment).is_some() {
            apply_process_provider_override(&mut detailed.sources);
        }
        Ok(detailed)
    }

    /// Loads the subset of settings shown at startup.
    pub async fn startup_status(&self, environment: &dyn Environment) -> Result<StartupStatusSettings, LoadError> {
        match self.short_read().await {
            Ok(settings) => Ok(settings),
            Err(_) => Ok(StartupStatusSettings::from_settings(&self.merged(environment).await?)),
        }
    }

    /// The startup settings, read straight out of the files.
    async fn short_read(&self) -> Result<StartupStatusSettings, LoadError> {
        let mut settings = StartupStatusSettings::new();
        let stated = self.profile_document().await?;

        if let Some(text) = self.workspace_document().await? {
            settings.merge(StartupStatusReader::new(SettingsLayer::Project).read_json(&text)?);
        }

        if let Some(text) = stated {
            let document: serde_json::Value = serde_json::from_str(&text).map_err(|_| SettingsParseError::NotJson)?;
            let reader = StartupStatusReader::new(SettingsLayer::Profile);
            settings.merge(reader.read(&document)?);
            if let Some(root) = self.paths.workspace_root().to_str() {
                settings.merge(reader.read_workspace_overrides(&document, root)?);
            }
        }

        Ok(settings)
    }

    /// Lays the workspace's own file over what is there so far.
    async fn lay_on_workspace_file(&self, settings: &mut Settings) -> Result<(), LoadError> {
        let Some(text) = self.workspace_document().await? else {
            return Ok(());
        };
        let stated = SettingsReader::new(SettingsLayer::Project).read_json(&text)?;
        settings
            .merge(stated)
            .map_err(SettingsParseError::TooManyModelPreferences)?;
        Ok(())
    }

    /// What the person's own settings file holds, if they have one.
    async fn profile_document(&self) -> Result<Option<String>, LoadError> {
        let Some(profile) = self.profile else {
            return Ok(None);
        };
        match profile.load_primary().await? {
            PrimaryLoad::Absent => Ok(None),
            PrimaryLoad::Valid(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| LoadError::InvalidFormat),
            PrimaryLoad::Invalid => Err(LoadError::InvalidFormat),
            PrimaryLoad::Oversized => Err(LoadError::TooLarge),
        }
    }

    /// What the person's own settings hold, reporting whatever is wrong.
    ///
    /// Anything that stops the file being read also stops it being written:
    /// The runtime does not rewrite a file it could not understand, because rewriting
    /// it is how the part it could not understand gets thrown away.
    async fn detailed_user_document(&self, load: &mut DetailedLoad) -> Option<Value> {
        let profile = self.profile?;
        let primary = match profile.load_primary().await {
            Ok(primary) => primary,
            Err(error) => {
                load.user_settings_unwritable();
                load.deny_everything_until_rules_can_be_read();
                load.report(ConfigDiagnostic::new(ConfigLayer::User, diagnostic_cause(&error)));
                return None;
            }
        };

        match primary {
            PrimaryLoad::Absent => None,
            PrimaryLoad::Invalid => {
                self.unreadable_profile(load, ConfigDiagnosticCause::MalformedSettings)
                    .await;
                None
            }
            PrimaryLoad::Oversized => {
                self.unreadable_profile(load, ConfigDiagnosticCause::SettingsTooLarge)
                    .await;
                None
            }
            PrimaryLoad::Valid(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(document) if document.is_object() => Some(document),
                _ => {
                    load.user_settings_unwritable();
                    load.deny_everything_until_rules_can_be_read();
                    load.report(ConfigDiagnostic::new(
                        ConfigLayer::User,
                        ConfigDiagnosticCause::MalformedSettings,
                    ));
                    None
                }
            },
        }
    }

    /// Reports an unreadable settings file, and where an older one still is.
    ///
    /// The saved copy is named rather than restored, because the file the runtime could
    /// not read is the one the person last edited and losing it is worse than
    /// starting without it.
    async fn unreadable_profile(&self, load: &mut DetailedLoad, cause: ConfigDiagnosticCause) {
        load.user_settings_unwritable();
        load.deny_everything_until_rules_can_be_read();
        load.report(ConfigDiagnostic::new(ConfigLayer::User, cause));

        let Some(profile) = self.profile else {
            return;
        };
        if let Ok(Some(path)) = profile.newest_valid_backup_path().await {
            load.report(
                ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::ManualBackupAvailable)
                    .recoverable_at(path.to_string_lossy().into_owned()),
            );
        }
    }

    /// Lays the workspace's own file on, reporting whatever is wrong with it.
    async fn lay_on_project_document(&self, load: &mut DetailedLoad) {
        let text = match self.workspace_document().await {
            Ok(Some(text)) => text,
            Ok(None) => return,
            Err(LoadError::TooLarge) => {
                load.report(ConfigDiagnostic::new(
                    ConfigLayer::Project,
                    ConfigDiagnosticCause::SettingsTooLarge,
                ));
                return;
            }
            Err(_) => {
                load.report(ConfigDiagnostic::new(
                    ConfigLayer::Project,
                    ConfigDiagnosticCause::MalformedSettings,
                ));
                return;
            }
        };

        match serde_json::from_str::<Value>(&text) {
            Ok(document) if document.is_object() => load.project_document(&document),
            _ => load.report(ConfigDiagnostic::new(
                ConfigLayer::Project,
                ConfigDiagnosticCause::MalformedSettings,
            )),
        }
    }

    /// What the directories this workspace's block saved resolve to now.
    ///
    /// A spelling is resolved against the filesystem every time, because the
    /// directory it named may have moved, been replaced by a symlink, or gone
    /// away since the person wrote it down.
    async fn saved_directories(&self, document: &Value) -> SavedDirectoriesOutcome {
        let Some(root) = self.paths.workspace_root().to_str() else {
            return SavedDirectoriesOutcome::Unstated;
        };
        let Some(value) = document
            .get("workspaces")
            .and_then(|workspaces| workspaces.get(root))
            .and_then(|overrides| overrides.get("additional_directories"))
        else {
            return SavedDirectoriesOutcome::Unstated;
        };

        let Ok(saved) = read_saved_directories(value) else {
            return SavedDirectoriesOutcome::Unusable;
        };
        let Ok(primary) = WorkspaceRoot::new(self.paths.workspace_root()) else {
            return SavedDirectoriesOutcome::Unusable;
        };
        let identities = DirectoryIdentities::new(Arc::clone(&self.files));
        let Ok(access) = WorkspaceAccess::load(&identities, &primary, &saved, &[], false).await else {
            return SavedDirectoriesOutcome::Unusable;
        };

        SavedDirectoriesOutcome::Resolved(SavedDirectories {
            identities: access.saved_directories().into_iter().map(Path::to_path_buf).collect(),
            sources: access
                .saved_sources()
                .iter()
                .map(|source| source.source().to_path_buf())
                .collect(),
        })
    }

    /// What the workspace's own settings file holds, if it has one.
    async fn workspace_document(&self) -> Result<Option<String>, LoadError> {
        read_optional_file(&*self.files, &self.paths.workspace_settings()).await
    }
}

/// Reads configured providers from the profile settings store.
pub async fn load_configured_providers(profile: &Store) -> Result<Registry, LoadError> {
    match profile.load_primary().await? {
        PrimaryLoad::Absent => Ok(Registry::default()),
        PrimaryLoad::Invalid => Err(LoadError::InvalidFormat),
        PrimaryLoad::Oversized => Err(LoadError::TooLarge),
        PrimaryLoad::Valid(bytes) => {
            let document: Value = serde_json::from_slice(&bytes).map_err(|_| LoadError::InvalidFormat)?;
            let Some(providers) = document.get("providers") else {
                return Ok(Registry::default());
            };
            Ok(Registry::parse(providers).map_err(SettingsParseError::ConfiguredProvider)?)
        }
    }
}

/// What a person is told when their own settings store cannot be read.
///
/// Only the two failures a person can act on are named. Everything else is
/// reported as a settings file the runtime could not read, because the distinction
/// between a truncated file and a file holding something other than settings
/// is not one the person can do anything different about.
#[must_use]
pub const fn diagnostic_cause(error: &StoreError) -> ConfigDiagnosticCause {
    match error {
        StoreError::PathUnsafe => ConfigDiagnosticCause::DurablePathUnsafe,
        StoreError::PermissionsUnsupported => ConfigDiagnosticCause::PrivateStatePermissionsUnsupported,
        _ => ConfigDiagnosticCause::MalformedSettings,
    }
}

/// A settings file that may not be there, refused if it is too long to be one.
///
/// The length is checked before the read rather than after it, so a file somebody pointed at a
/// gigabyte of something else is not read into memory to find that out.
async fn read_optional_file(files: &dyn FileSystem, path: &Path) -> Result<Option<String>, LoadError> {
    let metadata = match files.metadata(path).await {
        Ok(metadata) => metadata,
        Err(FsError::NotFound(_)) => return Ok(None),
        Err(error) => return Err(LoadError::Read(error)),
    };
    if !metadata.is_file || metadata.len > MAX_SETTINGS_BYTES as u64 {
        return Err(LoadError::TooLarge);
    }

    let bytes = files.read_prefix(path, MAX_SETTINGS_BYTES + 1).await?;
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(LoadError::TooLarge);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| SettingsParseError::NotJson.into())
}

#[cfg(test)]
mod tests;
