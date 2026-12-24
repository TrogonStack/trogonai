//! Reading one settings file into what it states.
//!
//! A settings file is written by a person, so every value in it is checked
//! before it becomes a setting, and a file with one bad value is refused whole
//! rather than half applied. That is what makes it safe for everything
//! downstream to hold a value rather than the text it was written as: a value
//! that could not be read never became one.

use std::str::FromStr as _;

use serde_json::{Map, Value};

use trogonai_harness_contracts::{PermissionAction, PermissionMode, ToolChoice};
use trogonai_harness_permissions::{PermissionRule, PermissionRuleSet};
use trogonai_harness_tooling::OutputLimit;
use trogonai_harness_types::Channel;
use trogonai_harness_types::config::{CredentialSource, ReasoningEffort};
use trogonai_harness_types::{ProviderId, ProviderOrder};

use crate::configured_provider::Registry;
use crate::context_limits::parse_json_object;
use crate::settings::Settings;
use crate::settings_model::SettingsModel;
pub use crate::settings_parse_error::SettingsParseError;
use crate::skill_authorities::{SKILL_SYMLINK_AUTHORITIES_KEY, SkillSymlinkAuthorities};
use crate::steps::MaxAgentSteps;

mod constants;
use constants::PADDING;

/// Which settings a file is allowed to state.
///
/// A project file travels with the code, so it may describe the project but
/// not the person reading it. The keys it is not allowed to state are not
/// refused: they are read by nobody and reported as ignored, because a file
/// checked in by somebody else is not a file the reader can be asked to fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsLayer {
    /// The person's profile-wide settings file.
    Profile,
    /// Profile settings scoped to one workspace directory.
    ProfileWorkspace,
    /// Project settings checked in beside the workspace.
    Project,
}

/// Reads settings files of one layer.
#[derive(Debug, Clone, Copy)]
pub struct SettingsReader {
    /// Which settings the file being read is allowed to state.
    layer: SettingsLayer,
    /// Whether a container this file states as something other than an object
    /// is read as stating nothing rather than refused.
    tolerate_non_object_containers: bool,
}

impl SettingsReader {
    /// Reads files of one layer.
    #[must_use]
    pub const fn new(layer: SettingsLayer) -> Self {
        Self {
            layer,
            tolerate_non_object_containers: false,
        }
    }

    /// Read a grouping key that is not an object as stating nothing.
    ///
    /// Only what this run itself passes in is read this way. A file on disk is
    /// still refused, because a `statusLine` a person wrote as a string is a
    /// mistake they can see and fix.
    #[must_use]
    pub const fn tolerating_non_object_containers(mut self) -> Self {
        self.tolerate_non_object_containers = true;
        self
    }

    /// What this JSON document states.
    ///
    /// # Errors
    ///
    /// Returns the first thing wrong with the document. A file is applied whole
    /// or not at all, so there is nothing to be gained by reading past it.
    pub fn read(&self, root: &Value) -> Result<Settings, SettingsParseError> {
        let root = root.as_object().ok_or(SettingsParseError::NotAnObject)?;
        let mut settings = Settings::new();
        if self.layer == SettingsLayer::Profile
            && let Some(value) = root.get("providers")
        {
            settings.providers = Some(Registry::parse(value)?);
        }
        if self.layer != SettingsLayer::Project {
            self.read_profile_only(&mut settings, root)?;
        } else if let Some(value) = root.get(crate::language_servers::LANGUAGE_SERVERS_KEY) {
            // A project may name servers, but only as workspace servers: they
            // run once the person approves them, never in place of their own.
            settings.workspace_language_servers = Some(crate::language_servers::LanguageServers::parse(value)?);
        }
        if self.layer == SettingsLayer::ProfileWorkspace {
            let approvals = crate::language_servers::LanguageServerApprovals::parse(root)?;
            if !approvals.is_empty() {
                settings.language_server_approvals = Some(approvals);
            }
        }
        self.read_project_safe(&mut settings, root)?;
        Ok(settings)
    }

    /// What this JSON text states.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsParseError::NotJson`] when the text is not JSON, and
    /// otherwise whatever [`Self::read`] finds wrong with it.
    pub fn read_json(&self, text: &str) -> Result<Settings, SettingsParseError> {
        let root: Value = serde_json::from_str(text).map_err(|_| SettingsParseError::NotJson)?;
        self.read(&root)
    }

    /// The settings only a person's own file may state.
    fn read_profile_only(&self, settings: &mut Settings, root: &Map<String, Value>) -> Result<(), SettingsParseError> {
        if root.contains_key("skill_match_fuzzy") {
            return Err(SettingsParseError::RetiredSkillMatchFuzzy);
        }

        if let Some(raw) = string_at(root, "model")? {
            settings
                .models
                .set(ProviderId::Gateway, read_model(raw)?)
                .map_err(SettingsParseError::TooManyModelPreferences)?;
        }
        if let Some(raw) = string_at(root, "provider")? {
            settings.provider = Some(ProviderId::parse(raw).ok_or(SettingsParseError::UnknownValue {
                key: "provider",
                expected: "a provider",
            })?);
        }
        if let Some(raw) = string_at(root, "codex_model")? {
            settings
                .models
                .set(ProviderId::Codex, read_model(raw)?)
                .map_err(SettingsParseError::TooManyModelPreferences)?;
        }
        if let Some(raw) = string_at(root, "grok_model")? {
            settings
                .models
                .set(ProviderId::Grok, read_model(raw)?)
                .map_err(SettingsParseError::TooManyModelPreferences)?;
        }
        if let Some(raw) = string_at(root, "review_model")? {
            settings.review_model = Some(read_model(raw.trim_matches(PADDING))?);
        }
        if let Some(models) = object_at(root, "models", false)? {
            for (key, value) in models {
                let provider = ProviderId::parse(key).ok_or(SettingsParseError::UnknownValue {
                    key: "models",
                    expected: "a provider name",
                })?;
                let raw = value.as_str().ok_or(SettingsParseError::WrongType {
                    key: "models",
                    expected: "a string",
                })?;
                settings
                    .models
                    .set(provider, read_model(raw)?)
                    .map_err(SettingsParseError::TooManyModelPreferences)?;
            }
        }
        if let Some(raw) = string_at(root, "permission_mode")? {
            settings.permission_mode = Some(PermissionMode::parse(raw).ok_or(SettingsParseError::UnknownValue {
                key: "permission_mode",
                expected: "a permission mode",
            })?);
        }
        if let Some(raw) = string_at(root, "credential_source")? {
            settings.credential_source =
                Some(
                    CredentialSource::from_str(raw).map_err(|_| SettingsParseError::UnknownValue {
                        key: "credential_source",
                        expected: "a credential source",
                    })?,
                );
        }
        if let Some(value) = bool_at(root, "yolo_acknowledged")? {
            settings.yolo_acknowledged = Some(value);
        }
        if let Some(value) = root.get("context_limits") {
            settings.context_limits = parse_json_object(value)?;
        }
        if let Some(raw) = string_at(root, "first_call_tool_choice")? {
            settings.first_call_tool_choice = read_first_call_tool_choice(raw);
        }
        if let Some(value) = bool_at(root, "ultrafast_mode")? {
            settings.service_tier =
                Some(trogonai_harness_types::service_tier::ServiceTierPreference::from_enabled(value));
        }
        if let Some(value) = bool_at(root, "fast_mode")? {
            settings.fast_mode = Some(value);
        }
        if let Some(value) = bool_at(root, "slash_menu_categories")? {
            settings.slash_menu_categories = Some(value);
        }
        if let Some(value) = bool_at(root, "collapse_tool_calls")? {
            settings.collapse_tool_calls = Some(value);
        }
        if let Some(value) = bool_at(root, "session_titles")? {
            settings.session_titles = Some(value);
        }
        if let Some(value) = bool_at(root, "auto_upgrade")? {
            settings.auto_upgrade = Some(value);
        }
        if let Some(raw) = string_at(root, "update_channel")? {
            settings.update_channel = Some(Channel::parse(raw).ok_or(SettingsParseError::UnknownValue {
                key: "update_channel",
                expected: "a release channel",
            })?);
        }
        if let Some(raw) = string_at(root, "theme")? {
            if raw.is_empty() {
                return Err(SettingsParseError::WrongType {
                    key: "theme",
                    expected: "a non-empty string",
                });
            }
            settings.theme = Some(raw.to_owned());
        }
        if let Some(value) = bool_at(root, "startup_scrollback")? {
            settings.startup_scrollback = Some(value);
        }
        if let Some(value) = root.get(SKILL_SYMLINK_AUTHORITIES_KEY) {
            settings.skill_symlink_authorities = Some(SkillSymlinkAuthorities::parse(value)?);
        }
        if let Some(prompt_history) = object_at(root, "prompt_history", false)? {
            settings.prompt_history_enabled = bool_at(prompt_history, "enabled")?;
        }
        if let Some(effort) = root.get("effort") {
            settings.effort = Some(read_effort(effort)?);
        }
        settings.statusline_context = aliased_bool(
            root,
            "status_line",
            "statusLine",
            "context",
            self.tolerate_non_object_containers,
        )?;
        settings.statusline_session = aliased_bool(
            root,
            "status_line",
            "statusLine",
            "session",
            self.tolerate_non_object_containers,
        )?;
        if !self.tolerate_non_object_containers {
            settings.statusline_workspace = aliased_bool(root, "status_line", "statusLine", "workspace", false)?;
            settings.statusline_plan = aliased_bool(root, "status_line", "statusLine", "plan", false)?;
        }
        settings.notification_turn_end = aliased_bool(root, "sound", "notifications", "turn_end", false)?;
        settings.notification_attention_required =
            aliased_bool(root, "sound", "notifications", "attention_required", false)?;
        settings.notification_max = aliased_bool(root, "sound", "notifications", "max", false)?;
        if let Some(permission) = root.get("permission") {
            settings.permission_rules = Some(read_permission_rules(permission)?);
        }
        if let Some(value) = root.get(crate::language_servers::LANGUAGE_SERVERS_KEY) {
            settings.language_servers = Some(crate::language_servers::LanguageServers::parse(value)?);
        }
        if let Some(value) = root.get(crate::language_servers::LANGUAGE_SERVER_DIAGNOSTICS_KEY) {
            settings.language_server_timings = Some(crate::language_servers::LanguageServerTimings::parse(value)?);
        }
        if let Some(value) = root.get(crate::checks::CHECKS_KEY) {
            settings.checks = Some(crate::checks::Checks::parse(value)?);
        }
        Ok(())
    }

    /// The settings any file may state.
    fn read_project_safe(&self, settings: &mut Settings, root: &Map<String, Value>) -> Result<(), SettingsParseError> {
        if let Some(count) = integer_at(root, "max_agent_steps")? {
            settings.max_agent_steps = Some(read_max_agent_steps(count)?);
        }
        if let Some(count) = integer_at(root, "max_subagent_steps")? {
            settings.max_subagent_steps = Some(read_step_cap("max_subagent_steps", count)?);
        }
        if let Some(count) = integer_at(root, "max_turn_tokens")? {
            settings.max_turn_tokens = Some(read_count_cap(
                "max_turn_tokens",
                count,
                "a number of tokens",
                crate::MaxTurnTokens::from_count,
            )?);
        }
        if let Some(count) = integer_at(root, "max_running_subagents")? {
            settings.max_running_subagents = Some(read_count_cap(
                "max_running_subagents",
                count,
                "a number of child sessions",
                crate::MaxRunningSubagents::from_count,
            )?);
        }
        if let Some(count) = integer_at(root, "max_session_tokens")? {
            settings.max_session_tokens = Some(read_count_cap(
                "max_session_tokens",
                count,
                "a number of tokens",
                crate::MaxSessionTokens::from_count,
            )?);
        }
        if let Some(value) = bool_at(root, "subagent_worktrees")? {
            settings.subagent_worktrees = Some(value);
        }
        if let Some(value) = bool_at(root, "project_notes")? {
            settings.project_notes = Some(value);
        }
        if let Some(value) = bool_at(root, "session_history")? {
            settings.session_history = Some(value);
        }
        if let Some(value) = bool_at(root, "notes_review")? {
            settings.notes_review = Some(value);
        }
        if let Some(value) = bool_at(root, "prompt_cache_keepalive")? {
            settings.prompt_cache_keepalive = Some(value);
        }
        if let Some(bytes) = integer_at(root, "max_tool_result_bytes")? {
            let bytes = usize::try_from(bytes)
                .ok()
                .filter(|bytes| *bytes >= OutputLimit::MIN_CONFIGURED_BYTES)
                .ok_or(SettingsParseError::UnknownValue {
                    key: "max_tool_result_bytes",
                    expected: "a size trogonai can hold a result down to",
                })?;
            settings.max_tool_result_bytes = Some(bytes);
        }
        if let Some(value) = bool_at(root, "context")? {
            settings.context = Some(value);
        }
        if let Some(value) = root.get("provider_order") {
            settings.provider_order = Some(read_provider_order(value)?);
        }
        if let Some(value) = bool_at(root, "provider_strict")? {
            settings.provider_strict = Some(value);
        }
        Ok(())
    }
}

/// The gateway providers a file lists, first preference first.
pub(crate) fn read_provider_order(value: &Value) -> Result<ProviderOrder, SettingsParseError> {
    const KEY: &str = "provider_order";
    let items = value.as_array().ok_or(SettingsParseError::WrongType {
        key: KEY,
        expected: "a list",
    })?;
    let slugs = items
        .iter()
        .map(|item| {
            item.as_str().ok_or(SettingsParseError::WrongType {
                key: KEY,
                expected: "a list of strings",
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    ProviderOrder::from_slugs(slugs).map_err(|_| SettingsParseError::UnknownValue {
        key: KEY,
        expected: "at most eight distinct gateway providers",
    })
}

/// The model a file names.
///
/// Shared with the startup-status read so a model one of them accepts is a
/// model the other accepts: a status line naming a model the full load will
/// refuse would be answering a question about a file nobody is running under.
pub(crate) fn read_model(raw: &str) -> Result<SettingsModel, SettingsParseError> {
    SettingsModel::new(raw).map_err(|_| SettingsParseError::Model)
}

/// How many steps a file lets one run take.
pub(crate) fn read_max_agent_steps(count: i64) -> Result<MaxAgentSteps, SettingsParseError> {
    read_step_cap("max_agent_steps", count)
}

/// The step cap `key` states, where zero is no cap and a negative count is
/// not a count.
fn read_step_cap(key: &'static str, count: i64) -> Result<MaxAgentSteps, SettingsParseError> {
    read_count_cap(key, count, "a number of steps", MaxAgentSteps::from_count)
}

/// The cap `key` states as a count of `expected`, where zero is no cap and a
/// negative count is not a count.
fn read_count_cap<Count: TryFrom<i64>, Cap>(
    key: &'static str,
    count: i64,
    expected: &'static str,
    cap: impl FnOnce(Count) -> Cap,
) -> Result<Cap, SettingsParseError> {
    Count::try_from(count)
        .map(cap)
        .map_err(|_| SettingsParseError::UnknownValue { key, expected })
}

/// What the model is told about tools on the first call of a turn.
///
/// A word that names no choice is left unstated rather than refusing the file,
/// which is the one place a settings file forgives itself: this key was added
/// after people had already written files, and refusing a file over it would
/// take away every other setting in it too.
///
/// Only the two standing choices are settings. Requiring a call is a decision
/// about one turn, made by the code that knows what the turn is for, and a
/// file that could impose it on every first call would be imposing it on turns
/// that have no tool to call.
fn read_first_call_tool_choice(raw: &str) -> Option<ToolChoice> {
    let choice = ToolChoice::from_str(raw.trim_matches(PADDING)).ok()?;
    matches!(choice, ToolChoice::Auto | ToolChoice::None).then_some(choice)
}

/// How hard the model was told to think.
///
/// A stated null is how a person turns the setting off from a file that cannot
/// remove the key, so it means the same as asking for whatever the model does
/// by itself.
pub(crate) fn read_effort(value: &Value) -> Result<ReasoningEffort, SettingsParseError> {
    if value.is_null() {
        return Ok(ReasoningEffort::Auto);
    }
    let raw = value.as_str().ok_or(SettingsParseError::WrongType {
        key: "effort",
        expected: "not a name",
    })?;
    ReasoningEffort::from_str(raw).map_err(|_| SettingsParseError::UnknownValue {
        key: "effort",
        expected: "an effort level",
    })
}

/// The rules one file states.
///
/// Three spellings say the same thing at different widths: one action covering
/// everything, one action per permission, or one action per target within a
/// permission. A person writing the narrow form should not have to write the
/// wide one first, and a person writing the wide one should not have to name
/// every permission the runtime has.
///
/// A target's action may also be written `{ "action": "deny", "fix": "..." }`,
/// where `fix` is what the model is told to do instead when the rule refuses a
/// call. Only that narrowest form takes one, because at the permission level an
/// object already means a set of targets.
fn read_permission_rules(value: &Value) -> Result<PermissionRuleSet, SettingsParseError> {
    if let Some(action) = value.as_str() {
        return Ok(PermissionRuleSet::new(vec![PermissionRule::new(
            "*",
            "*",
            read_permission_action(action)?,
        )]));
    }

    let permissions = value.as_object().ok_or(SettingsParseError::WrongType {
        key: "permission",
        expected: "neither an action nor a set of them",
    })?;

    let mut rules = Vec::new();
    for (permission, targets) in permissions {
        let permission = permission.trim_matches(PADDING);
        if permission.is_empty() {
            return Err(SettingsParseError::UnknownValue {
                key: "permission",
                expected: "anything trogonai can be asked about",
            });
        }
        if let Some(action) = targets.as_str() {
            rules.push(PermissionRule::new(permission, "*", read_permission_action(action)?));
            continue;
        }
        let targets = targets.as_object().ok_or(SettingsParseError::WrongType {
            key: "permission",
            expected: "neither an action nor a set of them",
        })?;
        for (pattern, action) in targets {
            rules.push(read_target_rule(permission, pattern.trim_matches(PADDING), action)?);
        }
    }
    Ok(PermissionRuleSet::new(rules))
}

/// One target's rule, written as an action or as an action with a fix.
pub(crate) fn read_target_rule(
    permission: &str,
    pattern: &str,
    value: &Value,
) -> Result<PermissionRule, SettingsParseError> {
    let wrong_type = || SettingsParseError::WrongType {
        key: "permission",
        expected: "neither an action nor a set of them",
    };
    if let Some(action) = value.as_str() {
        return Ok(PermissionRule::new(
            permission,
            pattern,
            read_permission_action(action)?,
        ));
    }
    let object = value.as_object().ok_or_else(wrong_type)?;
    if object.keys().any(|key| !matches!(key.as_str(), "action" | "fix")) {
        return Err(SettingsParseError::UnknownValue {
            key: "permission",
            expected: "only an action and a fix",
        });
    }
    let action = string_at(object, "action")?.ok_or_else(wrong_type)?;
    let rule = PermissionRule::new(permission, pattern, read_permission_action(action)?);
    let Some(fix) = string_at(object, "fix")? else {
        return Ok(rule);
    };
    let fix = fix.trim();
    if fix.is_empty() || rule.action != PermissionAction::Deny {
        return Err(SettingsParseError::UnknownValue {
            key: "permission",
            expected: "a fix that says something, on a deny rule",
        });
    }
    Ok(rule.with_fix(fix))
}

/// What one rule says to do.
fn read_permission_action(raw: &str) -> Result<PermissionAction, SettingsParseError> {
    PermissionAction::parse(raw).ok_or(SettingsParseError::UnknownValue {
        key: "permission",
        expected: "what to do about a call",
    })
}

/// The truth value at `key`, if the file states one.
pub(crate) fn bool_at(object: &Map<String, Value>, key: &'static str) -> Result<Option<bool>, SettingsParseError> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => value.as_bool().map(Some).ok_or(SettingsParseError::WrongType {
            key,
            expected: "not true or false",
        }),
    }
}

/// The text at `key`, if the file states any.
pub(crate) fn string_at<'a>(
    object: &'a Map<String, Value>,
    key: &'static str,
) -> Result<Option<&'a str>, SettingsParseError> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => value.as_str().map(Some).ok_or(SettingsParseError::WrongType {
            key,
            expected: "not text",
        }),
    }
}

/// The whole number at `key`, if the file states one.
pub(crate) fn integer_at(object: &Map<String, Value>, key: &'static str) -> Result<Option<i64>, SettingsParseError> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => value.as_i64().map(Some).ok_or(SettingsParseError::WrongType {
            key,
            expected: "not a whole number",
        }),
    }
}

fn aliased_bool(
    root: &Map<String, Value>,
    canonical: &'static str,
    legacy: &'static str,
    child: &'static str,
    tolerate_non_object: bool,
) -> Result<Option<bool>, SettingsParseError> {
    let current = object_at(root, canonical, tolerate_non_object)?;
    let previous = object_at(root, legacy, tolerate_non_object)?;
    if let Some(value) = current.map(|object| bool_at(object, child)).transpose()?.flatten() {
        return Ok(Some(value));
    }
    previous
        .map(|object| bool_at(object, child))
        .transpose()
        .map(Option::flatten)
}

/// The grouping at `key`, if the file states one.
fn object_at<'a>(
    object: &'a Map<String, Value>,
    key: &'static str,
    tolerate_non_object: bool,
) -> Result<Option<&'a Map<String, Value>>, SettingsParseError> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => match value.as_object() {
            Some(nested) => Ok(Some(nested)),
            None if tolerate_non_object => Ok(None),
            None => Err(SettingsParseError::WrongType {
                key,
                expected: "not a group of settings",
            }),
        },
    }
}

#[cfg(test)]
mod tests;
