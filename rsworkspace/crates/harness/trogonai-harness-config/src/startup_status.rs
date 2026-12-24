//! The few settings a session reports before it has finished starting.
//!
//! A status line wants a few settings; the full merge reads every setting there
//! is, in every file there is, and validates all of them. So the same files are
//! read a second time for the few, and anything this read cannot make sense of
//! is handed back as an error rather than guessed at, because the caller's
//! answer to an error here is to run the full merge, which is the authority on
//! what the files say.

use serde_json::{Map, Value};

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_types::ReasoningEffort;

use crate::settings::Settings;
use crate::settings_parse::{
    SettingsLayer, SettingsParseError, integer_at, read_effort, read_max_agent_steps, read_model, string_at,
};
use crate::settings_patch::SettingsModel;
use crate::steps::MaxAgentSteps;

/// The few settings a session reports before it has finished starting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupStatusSettings {
    /// The model new turns run on.
    pub model: Option<SettingsModel>,
    /// The reasoning effort new turns start with.
    pub effort: Option<ReasoningEffort>,
    /// When the session asks before acting.
    pub permission_mode: Option<PermissionMode>,
    /// How many steps one run may take.
    pub max_agent_steps: Option<MaxAgentSteps>,
}

impl StartupStatusSettings {
    /// A status nobody has stated anything for yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Lays a stronger file over this one.
    ///
    /// Each of the few is decided by the last file to state it, and a file
    /// that stated nothing takes nothing away.
    pub fn merge(&mut self, incoming: Self) {
        let Self {
            model,
            effort,
            permission_mode,
            max_agent_steps,
        } = incoming;
        self.model = model.or(self.model.take());
        self.effort = effort.or(self.effort.take());
        self.permission_mode = permission_mode.or(self.permission_mode);
        self.max_agent_steps = max_agent_steps.or(self.max_agent_steps);
    }

    /// The startup settings, taken from settings that were merged the long way.
    ///
    /// This is what a caller falls back to when the short read cannot make
    /// sense of a file, and it is why the two reads have to agree about what a
    /// file states: the same session must not report one model before starting
    /// and run on another.
    #[must_use]
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            model: settings.active_model().cloned(),
            effort: settings.effort.clone(),
            permission_mode: settings.permission_mode,
            max_agent_steps: settings.max_agent_steps,
        }
    }
}

/// Reads the few out of a settings file.
#[derive(Debug, Clone, Copy)]
pub struct StartupStatusReader {
    /// Which settings the file being read is allowed to state.
    layer: SettingsLayer,
}

impl StartupStatusReader {
    /// Reads files of one layer.
    #[must_use]
    pub const fn new(layer: SettingsLayer) -> Self {
        Self { layer }
    }

    /// What this document states about the few.
    ///
    /// # Errors
    ///
    /// Returns the first thing wrong with the document, which tells the caller
    /// to fall back to the full merge rather than report a guess.
    pub fn read(&self, root: &Value) -> Result<StartupStatusSettings, SettingsParseError> {
        let root = root.as_object().ok_or(SettingsParseError::NotAnObject)?;
        read_object(root, self.layer)
    }

    /// What this JSON text states about the few.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsParseError::NotJson`] when the text is not JSON, and
    /// otherwise whatever [`Self::read`] finds wrong with it.
    pub fn read_json(&self, text: &str) -> Result<StartupStatusSettings, SettingsParseError> {
        let root: Value = serde_json::from_str(text).map_err(|_| SettingsParseError::NotJson)?;
        self.read(&root)
    }

    /// What this document states about the few *for one workspace*.
    ///
    /// Only the workspace block is read, so a file whose top level names a
    /// model states nothing here: what a person set for every workspace was
    /// already read by [`Self::read`], and reading it twice would let the
    /// override lose to the value it is supposed to override.
    ///
    /// The block is read as a person's own settings whatever layer this reader
    /// is for, because a workspace block only ever appears in a person's own
    /// file: it is where they keep what they want in one checkout and not the
    /// rest.
    ///
    /// # Errors
    ///
    /// Returns the first thing wrong with the block.
    pub fn read_workspace_overrides(
        &self,
        root: &Value,
        workspace: &str,
    ) -> Result<StartupStatusSettings, SettingsParseError> {
        let root = root.as_object().ok_or(SettingsParseError::NotAnObject)?;
        let Some(workspaces) = root.get("workspaces") else {
            return Ok(StartupStatusSettings::new());
        };
        let workspaces = workspaces.as_object().ok_or(SettingsParseError::NotAnObject)?;
        let mut settings = StartupStatusSettings::new();
        for (candidate, overrides) in workspaces {
            if candidate != workspace {
                continue;
            }
            let overrides = overrides.as_object().ok_or(SettingsParseError::NotAnObject)?;
            settings.merge(read_object(overrides, SettingsLayer::Profile)?);
        }
        Ok(settings)
    }

    /// What this JSON text states about the few for one workspace.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsParseError::NotJson`] when the text is not JSON, and
    /// otherwise whatever [`Self::read_workspace_overrides`] finds wrong.
    pub fn read_workspace_overrides_json(
        &self,
        text: &str,
        workspace: &str,
    ) -> Result<StartupStatusSettings, SettingsParseError> {
        let root: Value = serde_json::from_str(text).map_err(|_| SettingsParseError::NotJson)?;
        self.read_workspace_overrides(&root, workspace)
    }
}

/// The few keys, read out of one object.
fn read_object(root: &Map<String, Value>, layer: SettingsLayer) -> Result<StartupStatusSettings, SettingsParseError> {
    let mut settings = StartupStatusSettings::new();
    if layer == SettingsLayer::Profile {
        if let Some(raw) = string_at(root, "model")? {
            settings.model = Some(read_model(raw)?);
        }
        if let Some(value) = root.get("effort") {
            settings.effort = Some(read_effort(value)?);
        }
        if let Some(raw) = string_at(root, "permission_mode")? {
            settings.permission_mode = Some(PermissionMode::parse(raw).ok_or(SettingsParseError::UnknownValue {
                key: "permission_mode",
                expected: "a permission mode",
            })?);
        }
    }
    if let Some(count) = integer_at(root, "max_agent_steps")? {
        settings.max_agent_steps = Some(read_max_agent_steps(count)?);
    }
    Ok(settings)
}

#[cfg(test)]
mod tests;
