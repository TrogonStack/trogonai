//! The production seams a session resume needs from `trogonai-harness-session`, composed
//! over the CLI's own home directory and file system.

mod constants;

use std::path::PathBuf;
use std::sync::Arc;

use constants::DEFAULT_MODEL;
use trogonai_harness_config::{ConfigPaths, OpenMode, SettingsLoader, SettingsModel, Store, StoreHost};
use trogonai_harness_host::{FileSystem, MapEnvironment, PrivateStore};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot};

/// Reads a workspace's merged settings out of a person's home directory.
///
/// Debug is a manual, field-skipping impl because the home directory and file
/// system arrive as trait objects that carry none of their own: printing this
/// seam says where its home is and nothing about what is behind it.
pub struct WorkspaceMigrationSettings {
    home: PrivateStore,
    home_path: PathBuf,
    files: Arc<dyn FileSystem>,
    host: StoreHost,
}

impl std::fmt::Debug for WorkspaceMigrationSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceMigrationSettings")
            .field("home_path", &self.home_path)
            .finish_non_exhaustive()
    }
}

impl WorkspaceMigrationSettings {
    /// `home` is the already-open home directory `home_path` names; `files`
    /// reads a workspace's own settings file off disk; `host` is what a
    /// settings store needs to reach the platform, even read-only.
    #[must_use]
    pub fn new(home: PrivateStore, home_path: PathBuf, files: Arc<dyn FileSystem>, host: StoreHost) -> Self {
        Self {
            home,
            home_path,
            files,
            host,
        }
    }
}

#[async_trait::async_trait]
impl MigrationSettings for WorkspaceMigrationSettings {
    async fn for_workspace(&self, workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        let default_model =
            trogonai_harness_types::id::ModelId::new(DEFAULT_MODEL).expect("the built-in default is valid");

        let selected = self
            .home
            .profile()
            .cloned()
            .unwrap_or_else(|| trogonai_harness_types::Profile::in_home(&self.home_path));
        let Ok(paths) =
            ConfigPaths::with_profile(Some(self.home_path.clone()), selected.clone(), workspace_root.as_path())
        else {
            return DurableSessionPreferences::new(default_model);
        };

        let profile = Store::from_profile(
            self.home.handle().as_ref(),
            &selected,
            OpenMode::ReadOnly,
            self.host.clone(),
        )
        .await
        .ok();

        let mut loader = SettingsLoader::new(&paths, Arc::clone(&self.files));
        if let Some(profile) = profile.as_ref() {
            loader = loader.reading_profile(profile);
        }
        let environment = MapEnvironment::new();
        let settings = loader
            .detailed(&environment)
            .await
            .unwrap_or_else(|_| trogonai_harness_config::DetailedSettings::default())
            .settings;

        let model = settings
            .active_model()
            .cloned()
            .map(SettingsModel::into_model_id)
            .unwrap_or(default_model);
        let effort = settings.effort.unwrap_or_default();
        let fast_mode = settings.fast_mode.unwrap_or(false);

        DurableSessionPreferences {
            provider: None,
            model,
            effort,
            fast_mode,
            service_tier: settings.service_tier.unwrap_or_default(),
        }
    }
}
