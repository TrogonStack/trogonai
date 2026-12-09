//! Read-only configuration does not compose credential or session stores.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use crate::json_object::{object, to_json};
use serde_json::Value;
use trogonai_harness_agent::startup_state::resolve_preferences;
use trogonai_harness_config::settings_registry::{SETTINGS, SettingDescriptor};
use trogonai_harness_config::{
    ConfigPaths, DetailedLoad, OpenMode, PrimaryLoad, SavedDirectoriesOutcome, Settings, SettingsLayer, SettingsReader,
    Store, StoreHost,
};
use trogonai_harness_host::{Clock, Entropy, Environment, FileSystem, Timer};

use super::Machine;
use crate::surface::config::{CommandError, CommandFn, Operation, ReadScope, Request};

pub(super) fn handler(machine: &Machine) -> CommandFn {
    let driver = Driver {
        environment: Arc::clone(&machine.environment),
        files: Arc::clone(&machine.files),
        clock: Arc::clone(&machine.clock),
        timer: Arc::clone(&machine.timer),
        entropy: Arc::clone(&machine.entropy),
        workspace: machine.working_directory.clone(),
    };
    Rc::new(move |request| futures_executor::block_on(driver.execute(request)))
}

struct Driver {
    environment: Arc<dyn Environment>,
    files: Arc<dyn FileSystem>,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: Arc<dyn Entropy>,
    workspace: PathBuf,
}

impl Driver {
    async fn execute(&self, request: Request) -> Result<Value, CommandError> {
        let selected = trogonai_harness_host::selected_profile(self.environment.as_ref())?;
        let actual_home = trogonai_harness_host::profile_home(self.environment.as_ref());
        let write = matches!(request.operation, Operation::Set(_) | Operation::Unset(_));
        if write && selected.is_none() {
            return Err(CommandError::NoProfile);
        }
        let host = StoreHost::new(
            Arc::clone(&self.clock),
            Arc::clone(&self.timer),
            Arc::clone(&self.entropy),
        );
        let mut profile_store = match selected.as_ref() {
            Some(profile) => {
                let parent = trogonai_harness_host_native::open_profile_parent(
                    profile,
                    actual_home.as_ref().map(trogonai_harness_host::HomeDirectory::as_path),
                    write,
                )?;
                let mode = if write { OpenMode::Writable } else { OpenMode::ReadOnly };
                Some(match parent {
                    Some(parent) => Store::from_profile(parent.as_ref(), profile, mode, host).await?,
                    None => Store::read_only_absent(profile.root(), host),
                })
            }
            None => None,
        };
        if let Operation::Set(mutation) | Operation::Unset(mutation) = &request.operation {
            let changed = !matches!(
                profile_store
                    .as_mut()
                    .ok_or(CommandError::NoProfile)?
                    .apply_config_setting(mutation.clone())
                    .await?,
                trogonai_harness_config::CommitOutcome::Unchanged
            );
            return Ok(object([
                ("kind", Value::from("config_change")),
                (
                    "action",
                    to_json(
                        &(if matches!(request.operation, Operation::Set(_)) {
                            "set"
                        } else {
                            "unset"
                        }),
                    ),
                ),
                ("key", to_json(&mutation.key())),
                ("value", to_json(&mutation.value())),
                ("changed", to_json(&changed)),
                (
                    "file",
                    to_json(&selected.as_ref().map(trogonai_harness_types::Profile::settings)),
                ),
            ]));
        }
        let paths = match selected.as_ref() {
            Some(profile) => ConfigPaths::with_profile(
                actual_home.map(trogonai_harness_host::HomeDirectory::into_path_buf),
                profile.clone(),
                &self.workspace,
            ),
            None => ConfigPaths::without_home(&self.workspace),
        }
        .map_err(|_| CommandError::InvalidLayer)?;
        let global = match profile_store.as_ref() {
            Some(store) => match store.load_primary().await? {
                PrimaryLoad::Absent => Value::Object(serde_json::Map::new()),
                PrimaryLoad::Valid(bytes) => serde_json::from_slice(&bytes).map_err(|_| CommandError::InvalidLayer)?,
                _ => return Err(CommandError::InvalidLayer),
            },
            None => Value::Object(serde_json::Map::new()),
        };
        let project = match self
            .files
            .read_prefix(
                &paths.workspace_settings(),
                trogonai_harness_config::MAX_SETTINGS_BYTES + 1,
            )
            .await
        {
            Ok(bytes) if bytes.len() <= trogonai_harness_config::MAX_SETTINGS_BYTES => {
                serde_json::from_slice(&bytes).map_err(|_| CommandError::InvalidLayer)?
            }
            Ok(_) => return Err(CommandError::InvalidLayer),
            Err(trogonai_harness_host::FsError::NotFound(_)) => Value::Object(serde_json::Map::new()),
            Err(error) => return Err(error.into()),
        };
        let workspace = global
            .get("workspaces")
            .and_then(|value| value.get(self.workspace.to_string_lossy().as_ref()))
            .cloned()
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
        let mut load = DetailedLoad::new();
        load.project_document(&project);
        load.user_document(&global).map_err(|_| CommandError::InvalidLayer)?;
        load.user_workspace_document(
            &global,
            self.workspace.to_string_lossy().as_ref(),
            SavedDirectoriesOutcome::Unstated,
        );
        let detailed = load.finish();
        let preferences = resolve_preferences(
            &detailed.settings,
            self.environment.as_ref(),
            trogonai_harness_config::MaxAgentSteps::default(),
        );
        let layers = [
            Layer::new(
                "project",
                project,
                SettingsLayer::Project,
                Some(paths.workspace_settings()),
            ),
            Layer::new("global", global, SettingsLayer::Profile, paths.user_settings()),
            Layer::new(
                "workspace",
                workspace,
                SettingsLayer::ProfileWorkspace,
                paths.user_settings(),
            ),
        ];
        let descriptors: Vec<_> = match request.operation {
            Operation::Get(descriptor) => vec![descriptor],
            _ => SETTINGS.iter().collect(),
        };
        let mut entries = Vec::new();
        for descriptor in descriptors {
            if matches!(request.operation, Operation::List) {
                for layer in &layers {
                    if !scope_includes(request.scope, layer.name) {
                        continue;
                    }
                    if descriptor.read(&layer.document).is_some() {
                        let admitted = layer.value(descriptor);
                        entries.push(object([
                            ("key", to_json(&descriptor.key)),
                            ("value", to_json(&admitted)),
                            ("origin", to_json(&layer.name)),
                            ("file", to_json(&layer.file)),
                            ("effective", to_json(&admitted.is_some())),
                            ("invalid_or_ignored", to_json(&admitted.is_none())),
                        ]));
                    }
                }
            } else if request.scope != ReadScope::Resolved {
                let layer = layers
                    .iter()
                    .find(|layer| scope_includes(request.scope, layer.name))
                    .ok_or(CommandError::InvalidLayer)?;
                let admitted = layer.value(descriptor);
                entries.push(object([
                    ("key", to_json(&descriptor.key)),
                    ("value", to_json(&admitted)),
                    (
                        "origin",
                        to_json(&(if admitted.is_some() { layer.name } else { "unset" })),
                    ),
                    ("file", to_json(&layer.file)),
                    (
                        "invalid_or_ignored",
                        to_json(&(descriptor.read(&layer.document).is_some() && admitted.is_none())),
                    ),
                ]));
            } else {
                let mut entry = object([
                    ("key", to_json(&descriptor.key)),
                    ("value", to_json(&preferences.value(descriptor))),
                    ("origin", Value::from("default")),
                ]);
                for layer in &layers {
                    if layer
                        .settings
                        .as_ref()
                        .is_some_and(|settings| stated(settings, descriptor))
                    {
                        entry["origin"] = to_json(&layer.name);
                        entry["file"] = to_json(&layer.file);
                    }
                }
                if let Some(variable) = environment_origin(descriptor, self.environment.as_ref()) {
                    entry["origin"] = Value::from("environment");
                    entry["variable"] = to_json(&variable);
                    // Assigning `variable` above already made the entry an object.
                    if let Some(fields) = entry.as_object_mut() {
                        fields.remove("file");
                    }
                    if variable == "TROGONAI_AGENT_THEME" {
                        let raw = self.environment.var(variable).unwrap_or_default();
                        trogonai_harness_text::theme::validate_theme_name(&raw)
                            .map_err(|_| CommandError::InvalidEnvironment(variable))?;
                        entry["value"] = to_json(&raw);
                    }
                }
                if !entry["value"].is_null() {
                    let admitted = descriptor
                        .parse_value(&entry["value"].to_string())
                        .map_err(|_| CommandError::InvalidLayer)?;
                    entry["value"] = admitted;
                }
                entries.push(entry);
            }
        }
        let unknown: Vec<_> = layers
            .iter()
            .filter(|layer| scope_includes(request.scope, layer.name))
            .flat_map(|layer| unknown_names(&layer.document))
            .collect();
        let diagnostics: Vec<_> = detailed
            .diagnostics
            .iter()
            .map(|diagnostic| {
                object([
                    ("layer", to_json(&diagnostic.layer().label())),
                    ("cause", to_json(&diagnostic.cause().label())),
                ])
            })
            .collect();
        Ok(object([
            ("kind", Value::from("config")),
            ("entries", to_json(&entries)),
            ("unknown_keys", to_json(&unknown)),
            ("diagnostics", to_json(&diagnostics)),
        ]))
    }
}

struct Layer {
    name: &'static str,
    document: Value,
    settings: Option<Settings>,
    file: Option<PathBuf>,
}

impl Layer {
    pub fn new(name: &'static str, document: Value, kind: SettingsLayer, file: Option<PathBuf>) -> Self {
        let reader = SettingsReader::new(kind);
        let mut settings = if kind == SettingsLayer::ProfileWorkspace {
            reader.tolerating_non_object_containers().read(&document).ok()
        } else {
            reader.read(&document).ok()
        };
        if kind == SettingsLayer::ProfileWorkspace
            && let Some(settings) = settings.as_mut()
        {
            settings.update_channel = None;
        }
        Self {
            name,
            document,
            settings,
            file,
        }
    }

    fn value(&self, descriptor: &SettingDescriptor) -> Option<Value> {
        if !self
            .settings
            .as_ref()
            .is_some_and(|settings| stated(settings, descriptor))
        {
            return None;
        }
        descriptor
            .read(&self.document)
            .and_then(|value| descriptor.parse_value(&value.to_string()).ok())
    }
}

fn scope_includes(scope: ReadScope, layer: &str) -> bool {
    match scope {
        ReadScope::Resolved => true,
        ReadScope::Global => layer == "global",
        ReadScope::Project => layer == "project",
        ReadScope::Workspace => layer == "workspace",
    }
}

fn stated(settings: &Settings, descriptor: &SettingDescriptor) -> bool {
    match descriptor.key {
        "context" => settings.context.is_some(),
        "max_agent_steps" => settings.max_agent_steps.is_some(),
        "max_subagent_steps" => settings.max_subagent_steps.is_some(),
        "max_turn_tokens" => settings.max_turn_tokens.is_some(),
        "max_session_tokens" => settings.max_session_tokens.is_some(),
        "max_running_subagents" => settings.max_running_subagents.is_some(),
        "max_tool_result_bytes" => settings.max_tool_result_bytes.is_some(),
        "slash_menu_categories" => settings.slash_menu_categories.is_some(),
        "collapse_tool_calls" => settings.collapse_tool_calls.is_some(),
        "session_titles" => settings.session_titles.is_some(),
        "auto_upgrade" => settings.auto_upgrade.is_some(),
        "update_channel" => settings.update_channel.is_some(),
        "startup_scrollback" => settings.startup_scrollback.is_some(),
        "prompt_history.enabled" => settings.prompt_history_enabled.is_some(),
        "status_line.context" => settings.statusline_context.is_some(),
        "status_line.session" => settings.statusline_session.is_some(),
        "status_line.workspace" => settings.statusline_workspace.is_some(),
        "status_line.plan" => settings.statusline_plan.is_some(),
        "sound.turn_end" => settings.notification_turn_end.is_some(),
        "sound.attention_required" => settings.notification_attention_required.is_some(),
        "sound.max" => settings.notification_max.is_some(),
        "theme" => settings.theme.is_some(),
        _ => false,
    }
}

fn environment_origin(descriptor: &SettingDescriptor, environment: &dyn Environment) -> Option<&'static str> {
    match descriptor.key {
        "max_agent_steps"
            if environment
                .var("TROGONAI_AGENT_MAX_AGENT_STEPS")
                .as_deref()
                .and_then(trogonai_harness_config::MaxAgentSteps::parse)
                .is_some() =>
        {
            Some("TROGONAI_AGENT_MAX_AGENT_STEPS")
        }
        "max_turn_tokens"
            if environment
                .var("TROGONAI_AGENT_MAX_TURN_TOKENS")
                .as_deref()
                .and_then(trogonai_harness_config::MaxTurnTokens::parse)
                .is_some() =>
        {
            Some("TROGONAI_AGENT_MAX_TURN_TOKENS")
        }
        "max_session_tokens"
            if environment
                .var("TROGONAI_AGENT_MAX_SESSION_TOKENS")
                .as_deref()
                .and_then(trogonai_harness_config::MaxSessionTokens::parse)
                .is_some() =>
        {
            Some("TROGONAI_AGENT_MAX_SESSION_TOKENS")
        }
        "auto_upgrade" if environment.var("TROGONAI_AGENT_AUTO_UPGRADE").as_deref() == Some("0") => {
            Some("TROGONAI_AGENT_AUTO_UPGRADE")
        }
        "sound.turn_end" | "sound.attention_required" | "sound.max"
            if environment
                .var("TROGONAI_AGENT_SOUND")
                .is_some_and(|value| !value.trim().is_empty()) =>
        {
            Some("TROGONAI_AGENT_SOUND")
        }
        "theme"
            if environment
                .var("TROGONAI_AGENT_THEME")
                .is_some_and(|value| !value.is_empty()) =>
        {
            Some("TROGONAI_AGENT_THEME")
        }
        _ => None,
    }
}

fn unknown_names(document: &Value) -> Vec<String> {
    let schema = trogonai_harness_config::settings_registry::settings_schema(
        trogonai_harness_config::settings_registry::ConfigScope::Profile,
    );
    let Some(object) = document.as_object() else {
        return Vec::new();
    };
    object
        .keys()
        .filter(|key| schema["properties"].get(key.as_str()).is_none())
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests;
