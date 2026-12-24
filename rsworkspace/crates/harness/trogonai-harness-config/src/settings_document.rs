//! What a change does to the settings document before anything writes it back.
//!
//! Everything here works on a parsed document and returns what it did. Deciding
//! whether that is worth writing, and writing it, belongs to the store.

use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Map, Number, Value};
use trogonai_harness_mcp::project_config::{
    DISABLED_SERVERS_KEY, ENABLE_ALL_KEY, ENABLED_SERVERS_KEY, apply_action, parse_choices,
};
use trogonai_harness_permissions::PermissionRule;
use trogonai_harness_types::ProviderId;
use trogonai_harness_workspace::{MAX_ADDITIONAL_DIRECTORIES, SavedSource};

use crate::language_servers::{APPROVED_LANGUAGE_SERVERS_KEY, REJECTED_LANGUAGE_SERVERS_KEY};
use crate::settings_parse::read_target_rule;
use crate::settings_patch::{
    AllowlistResetScope, CredentialSourcePatch, LanguageServerTrustAction, ModelPreferencePatch, PermissionMutation,
    PermissionPatch, PermissionScope, ProjectMcpMutation, StatuslineItem, UserSettingsPatch,
    WorkspaceDirectoryMutation, WorkspaceDirectoryPatch,
};

mod constants;
use constants::{
    ALLOW, DIRECTORIES_KEY, JUST_INSERTED, KEY_PADDING, NOTIFICATIONS_KEY, PATH_WAS_CHECKED, PERMISSION_KEY,
    PROMPT_HISTORY_KEY, SETTINGS_FILE, STATUSLINE_KEY, WORKSPACES_KEY, WRITE_CANNOT_FAIL,
};

/// Why a settings document cannot be changed.
///
/// The part that is wrong is named because it is the only thing anyone has to go on when a
/// hand-edited file stops being writable.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DocumentError {
    /// A restricted preference could not be applied to this document.
    #[error(transparent)]
    ConfigSetting(#[from] crate::settings_registry::ConfigSettingError),
    /// Something the runtime stores settings inside of is not an object.
    #[error("`{0}` in the settings file is not an object")]
    NotAnObject(&'static str),
    /// The saved directories are not a list of paths.
    #[error("`additional_directories` in the settings file is not a list of paths")]
    NotADirectoryList,
    /// The change would save more directories than the runtime tracks.
    #[error("a workspace reaches at most {MAX_ADDITIONAL_DIRECTORIES} additional directories")]
    TooManyDirectories,
}

/// One preference that used to be stored per workspace and is now stored once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserPreferenceField {
    /// The model new turns run on.
    Model,
    /// What the runtime asks before it acts.
    PermissionMode,
    /// How hard the model is asked to think.
    Effort,
    /// Whether faster inference is asked for.
    FastMode,
    /// Whether the slash menu groups its commands.
    SlashMenuCategories,
    /// Whether a group of tool calls is shown as one line.
    CollapseToolCalls,
    /// Which channel upgrades are taken from.
    UpdateChannel,
    /// Whether a new session replays what the last one showed.
    StartupScrollback,
    /// Whether typed prompts are remembered.
    PromptHistoryEnabled,
    /// Whether the statusline shows how much context is used.
    StatuslineContext,
    /// Whether the statusline shows which session this is.
    StatuslineSession,
    /// Whether the runtime names a session from its first prompt.
    SessionTitles,
}

impl UserPreferenceField {
    /// Every field, in the order they are migrated.
    pub const ALL: [Self; 12] = [
        Self::Model,
        Self::PermissionMode,
        Self::Effort,
        Self::FastMode,
        Self::SlashMenuCategories,
        Self::CollapseToolCalls,
        Self::UpdateChannel,
        Self::StartupScrollback,
        Self::PromptHistoryEnabled,
        Self::StatuslineContext,
        Self::StatuslineSession,
        Self::SessionTitles,
    ];

    /// This field's place in a [`MigrationFields`] set.
    const fn mask(self) -> u16 {
        1 << (self as u16)
    }

    /// The file the old value is copied to before it is moved.
    ///
    /// One file per field, so a migration that goes wrong for one preference
    /// leaves the others recoverable.
    #[must_use]
    pub const fn snapshot_name(self) -> &'static str {
        match self {
            Self::Model => "settings.json.preference-migration.model.json",
            Self::PermissionMode => "settings.json.preference-migration.permission_mode.json",
            Self::Effort => "settings.json.preference-migration.effort.json",
            Self::FastMode => "settings.json.preference-migration.fast_mode.json",
            Self::SlashMenuCategories => "settings.json.preference-migration.slash_menu_categories.json",
            Self::CollapseToolCalls => "settings.json.preference-migration.collapse_tool_calls.json",
            Self::UpdateChannel => "settings.json.preference-migration.update_channel.json",
            Self::StartupScrollback => "settings.json.preference-migration.startup_scrollback.json",
            Self::PromptHistoryEnabled => "settings.json.preference-migration.prompt_history_enabled.json",
            Self::StatuslineContext => "settings.json.preference-migration.statusline_context.json",
            Self::StatuslineSession => "settings.json.preference-migration.statusline_session.json",
            Self::SessionTitles => "settings.json.preference-migration.session_titles.json",
        }
    }
}

/// Which preferences a change moved out of a workspace section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MigrationFields(u16);

impl MigrationFields {
    /// Records that this field was moved.
    pub fn insert(&mut self, field: UserPreferenceField) {
        self.0 |= field.mask();
    }

    /// Whether this field was moved.
    #[must_use]
    pub const fn contains(self, field: UserPreferenceField) -> bool {
        self.0 & field.mask() != 0
    }

    /// Whether nothing was moved.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// What applying one change did to the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PatchApplication {
    /// Whether the document now says something it did not say before.
    pub changed: bool,
    /// Whether a connected workspace server may no longer connect.
    pub authority_reduced: bool,
    /// How many stored permission rules were dropped.
    pub permission_rules_removed: usize,
    /// How many per-workspace preference keys were retired.
    pub legacy_fields_removed: usize,
    /// How many workspace sections that retiring touched.
    pub legacy_workspaces_changed: usize,
    /// Which preferences were moved out of a workspace section.
    pub migration_fields: MigrationFields,
}

/// Applies a change to the stored permission rules.
///
/// # Errors
///
/// Returns [`DocumentError`] when a key the runtime stores settings inside of holds
/// something other than an object.
pub fn apply_permission_mutation(
    root: &mut Value,
    mutation: &PermissionMutation,
) -> Result<PatchApplication, DocumentError> {
    match &mutation.scope {
        PermissionScope::User => {
            let object = root.as_object_mut().ok_or(DocumentError::NotAnObject(SETTINGS_FILE))?;
            apply_permission_patch(object, &mutation.patch)
        }
        PermissionScope::Local(workspace_root) => {
            let key = workspace_root.as_str();
            let workspace = workspace_object(root, key)?;
            let application = apply_permission_patch(workspace, &mutation.patch)?;
            remove_workspace_if_empty(root, key);
            Ok(application)
        }
    }
}

/// The section one workspace's settings live in, creating it if it is absent.
fn workspace_object<'a>(
    root: &'a mut Value,
    workspace_root: &str,
) -> Result<&'a mut Map<String, Value>, DocumentError> {
    let root_object = root.as_object_mut().ok_or(DocumentError::NotAnObject(SETTINGS_FILE))?;
    let workspaces = root_object
        .entry(WORKSPACES_KEY)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or(DocumentError::NotAnObject(WORKSPACES_KEY))?;
    workspaces
        .entry(workspace_root)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or(DocumentError::NotAnObject("a workspace section"))
}

/// Drops a workspace section that configures nothing, and the container with it.
fn remove_workspace_if_empty(root: &mut Value, workspace_root: &str) {
    let Some(root_object) = root.as_object_mut() else {
        return;
    };
    let workspaces_empty = {
        let Some(workspaces) = root_object.get_mut(WORKSPACES_KEY).and_then(Value::as_object_mut) else {
            return;
        };
        match workspaces.get(workspace_root).and_then(Value::as_object) {
            Some(workspace) if workspace.is_empty() => {}
            _ => return,
        }
        workspaces.shift_remove(workspace_root);
        workspaces.is_empty()
    };
    if workspaces_empty {
        root_object.shift_remove(WORKSPACES_KEY);
    }
}

/// Stores `value` under `key`, and says whether that changed anything.
fn put_string(object: &mut Map<String, Value>, key: &str, value: &str) -> bool {
    if object.get(key).and_then(Value::as_str) == Some(value) {
        return false;
    }
    object.insert(key.to_owned(), Value::String(value.to_owned()));
    true
}

/// The persisted spelling of a provider id.
fn provider_label(provider: ProviderId) -> String {
    provider.label().to_owned()
}

/// Stores a model preference under the bounded `models` collection.
///
/// # Errors
///
/// Returns [`DocumentError::NotAnObject`] when `models` holds something other
/// than an object.
fn put_model_preference(
    root: &mut Map<String, Value>,
    preference: &ModelPreferencePatch,
) -> Result<bool, DocumentError> {
    let mut changed = false;
    let models = match root.get_mut("models") {
        Some(value) => value.as_object_mut().ok_or(DocumentError::NotAnObject("models"))?,
        None => {
            root.insert("models".to_owned(), Value::Object(Map::new()));
            changed = true;
            root.get_mut("models")
                .and_then(Value::as_object_mut)
                .expect("models was just inserted")
        }
    };
    changed |= put_string(models, &provider_label(preference.provider), preference.model.as_str());
    let legacy_key = match preference.provider {
        ProviderId::Gateway => Some("model"),
        ProviderId::Codex => Some("codex_model"),
        ProviderId::Grok => Some("grok_model"),
        ProviderId::Configured(_) => None,
    };
    if let Some(legacy_key) = legacy_key
        && root.shift_remove(legacy_key).is_some()
    {
        changed = true;
    }
    Ok(changed)
}

/// Applies a change to which workspace language servers are trusted.
///
/// Approving a server takes it off the declined list, and declining one takes
/// back its approval, so the two never disagree about a name.
///
/// # Errors
///
/// Returns [`DocumentError`] when a key the runtime stores settings inside of
/// holds something other than what it stores settings in.
pub fn apply_language_server_trust(
    root: &mut Value,
    mutation: &crate::settings_patch::LanguageServerTrustMutation,
) -> Result<PatchApplication, DocumentError> {
    let workspace_key = mutation.workspace_root().as_str();
    let workspace = workspace_object(root, workspace_key)?;
    let current = crate::language_servers::LanguageServerApprovals::parse(workspace)
        .map_err(|_| DocumentError::NotAnObject("saved language server choices"))?;
    let mut approved = current.approved.clone();
    let mut rejected = current.rejected.clone();
    let name = mutation.action().name().to_owned();
    approved.remove(&name);
    rejected.retain(|declined| *declined != name);
    match mutation.action() {
        LanguageServerTrustAction::Approve { fingerprint, .. } => {
            approved.insert(name, fingerprint.clone());
        }
        LanguageServerTrustAction::Reject { .. } => rejected.push(name),
        LanguageServerTrustAction::Forget { .. } => {}
    }
    let authority_reduced = current
        .approved
        .iter()
        .any(|(name, fingerprint)| approved.get(name) != Some(fingerprint));
    let changed = approved != current.approved || rejected != current.rejected;
    if approved.is_empty() {
        workspace.shift_remove(APPROVED_LANGUAGE_SERVERS_KEY);
    } else {
        workspace.insert(
            APPROVED_LANGUAGE_SERVERS_KEY.to_owned(),
            Value::Object(
                approved
                    .into_iter()
                    .map(|(name, fingerprint)| (name, Value::String(fingerprint)))
                    .collect(),
            ),
        );
    }
    if rejected.is_empty() {
        workspace.shift_remove(REJECTED_LANGUAGE_SERVERS_KEY);
    } else {
        put_owned_string_array(workspace, REJECTED_LANGUAGE_SERVERS_KEY, &rejected);
    }
    remove_workspace_if_empty(root, workspace_key);
    Ok(PatchApplication {
        changed,
        authority_reduced,
        ..PatchApplication::default()
    })
}

/// Stores `values` under `key`, and says whether that changed anything.
fn put_string_array(object: &mut Map<String, Value>, key: &str, values: &[&str]) -> bool {
    if let Some(Value::Array(existing)) = object.get(key)
        && existing.len() == values.len()
        && existing
            .iter()
            .zip(values)
            .all(|(field, value)| field.as_str() == Some(*value))
    {
        return false;
    }
    object.insert(
        key.to_owned(),
        Value::Array(values.iter().map(|value| Value::String((*value).to_owned())).collect()),
    );
    true
}

/// How one rule is written in a settings file: the bare action, or the action with its fix.
fn rule_value(rule: &PermissionRule) -> Value {
    let action = Value::String(rule.action.label().to_owned());
    match &rule.fix {
        None => action,
        Some(fix) => {
            let mut object = Map::new();
            object.insert("action".to_owned(), action);
            object.insert("fix".to_owned(), Value::String(fix.clone()));
            Value::Object(object)
        }
    }
}

/// Applies a permission change inside one section.
fn apply_permission_patch(
    workspace: &mut Map<String, Value>,
    patch: &PermissionPatch,
) -> Result<PatchApplication, DocumentError> {
    match patch {
        PermissionPatch::Add(rule) => {
            let permission = permission_object(workspace, true)?.ok_or(DocumentError::NotAnObject(PERMISSION_KEY))?;
            let category_key = rule.permission.as_str();
            match permission.get(category_key) {
                Some(Value::Object(_)) => {}
                Some(existing) => {
                    let mut widened = Map::new();
                    widened.insert("*".to_owned(), existing.clone());
                    permission.insert(category_key.to_owned(), Value::Object(widened));
                }
                None => {
                    permission.insert(category_key.to_owned(), Value::Object(Map::new()));
                }
            }
            let category = permission
                .get_mut(category_key)
                .and_then(Value::as_object_mut)
                .expect(JUST_INSERTED);
            let stored = category
                .get(rule.pattern.as_str())
                .and_then(|value| read_target_rule(category_key, rule.pattern.as_str(), value).ok());
            // Adding a rule that is already there changes nothing, and adding it
            // again without a fix keeps the fix a person wrote by hand.
            if stored
                .is_some_and(|stored| stored.action == rule.action && (rule.fix.is_none() || rule.fix == stored.fix))
            {
                return Ok(PatchApplication::default());
            }
            category.insert(rule.pattern.as_str().to_owned(), rule_value(rule));
            Ok(PatchApplication {
                changed: true,
                ..PatchApplication::default()
            })
        }
        PermissionPatch::Remove { category, pattern } => {
            let permission_empty = match permission_object(workspace, false)? {
                None => return Ok(PatchApplication::default()),
                Some(permission) => {
                    let Some(category_key) = canonical_permission_key(permission, category.as_str()) else {
                        return Ok(PatchApplication::default());
                    };
                    let Some(rules) = permission.get_mut(&category_key).and_then(Value::as_object_mut) else {
                        return Ok(PatchApplication::default());
                    };
                    let Some(pattern_key) = canonical_permission_key(rules, pattern.as_str()) else {
                        return Ok(PatchApplication::default());
                    };
                    rules.shift_remove(&pattern_key);
                    if rules.is_empty() {
                        permission.shift_remove(&category_key);
                    }
                    permission.is_empty()
                }
            };
            if permission_empty {
                workspace.shift_remove(PERMISSION_KEY);
            }
            Ok(PatchApplication {
                changed: true,
                permission_rules_removed: 1,
                ..PatchApplication::default()
            })
        }
        PermissionPatch::Reset(scope) => {
            let (removed, permission_empty) = match permission_object(workspace, false)? {
                None => return Ok(PatchApplication::default()),
                Some(permission) => {
                    let mut removed = 0;
                    while remove_one_allowlist_rule(permission, *scope) {
                        removed += 1;
                    }
                    (removed, permission.is_empty())
                }
            };
            if permission_empty {
                workspace.shift_remove(PERMISSION_KEY);
            }
            Ok(PatchApplication {
                changed: removed > 0,
                permission_rules_removed: removed,
                ..PatchApplication::default()
            })
        }
    }
}

/// The stored rules inside one section, creating the container only when asked.
fn permission_object(
    workspace: &mut Map<String, Value>,
    create: bool,
) -> Result<Option<&mut Map<String, Value>>, DocumentError> {
    if workspace.contains_key(PERMISSION_KEY) {
        return workspace
            .get_mut(PERMISSION_KEY)
            .and_then(Value::as_object_mut)
            .ok_or(DocumentError::NotAnObject(PERMISSION_KEY))
            .map(Some);
    }
    if !create {
        return Ok(None);
    }
    workspace.insert(PERMISSION_KEY.to_owned(), Value::Object(Map::new()));
    Ok(workspace.get_mut(PERMISSION_KEY).and_then(Value::as_object_mut))
}

/// Drops one stored permission the reset covers, and says whether it found one.
///
/// Only a rule that permits something is dropped. A reset withdraws what was
/// granted; it does not quietly withdraw a refusal the person wrote down.
fn remove_one_allowlist_rule(permission: &mut Map<String, Value>, scope: AllowlistResetScope) -> bool {
    let mut found: Option<(String, Option<String>)> = None;
    for (key, value) in permission.iter() {
        if !scope_matches_category(scope, key) {
            continue;
        }
        match value {
            Value::String(action) if action.eq_ignore_ascii_case(ALLOW) => {
                found = Some((key.clone(), None));
                break;
            }
            Value::Object(rules) => {
                if let Some(rule_key) = rules
                    .iter()
                    .find(|(_, rule)| matches!(rule, Value::String(action) if action.eq_ignore_ascii_case(ALLOW)))
                    .map(|(rule_key, _)| rule_key.clone())
                {
                    found = Some((key.clone(), Some(rule_key)));
                    break;
                }
            }
            _ => {}
        }
    }

    let Some((category_key, rule_key)) = found else {
        return false;
    };
    match rule_key {
        None => {
            permission.shift_remove(&category_key);
        }
        Some(rule_key) => {
            let Some(rules) = permission.get_mut(&category_key).and_then(Value::as_object_mut) else {
                return false;
            };
            rules.shift_remove(&rule_key);
            if rules.is_empty() {
                permission.shift_remove(&category_key);
            }
        }
    }
    true
}

/// Whether a reset of this scope covers rules filed under this category.
fn scope_matches_category(scope: AllowlistResetScope, category: &str) -> bool {
    let canonical = category.trim_matches(KEY_PADDING);
    let is_url = matches!(canonical, "url" | "open_url" | "browser_navigate");
    let is_fetch = canonical == "web_fetch";
    match scope {
        AllowlistResetScope::All => true,
        AllowlistResetScope::Commands => canonical == "bash",
        AllowlistResetScope::Urls => is_url,
        AllowlistResetScope::WebFetchDomains => is_fetch,
        AllowlistResetScope::Tools => canonical != "bash" && !is_url && !is_fetch && canonical != "*",
    }
}

/// The key as the file spells it, for a name the runtime knows it by.
///
/// A person who indented a key by hand still meant the key, so the padded
/// spelling is matched and the padded spelling is what gets removed.
fn canonical_permission_key(object: &Map<String, Value>, expected: &str) -> Option<String> {
    object
        .keys()
        .find(|key| key.trim_matches(KEY_PADDING) == expected)
        .cloned()
}

/// Applies a change to the preferences that follow the person.
///
/// A preference that used to be stored per workspace is retired from every
/// workspace section the same run, so the value a person just set is the value
/// that wins everywhere rather than being shadowed by a copy they no longer
/// remember writing. What was retired is reported rather than acted on here,
/// because the store has to be able to save the old values before it agrees to
/// lose them.
///
/// # Errors
///
/// Returns [`DocumentError`] when a key the runtime stores settings inside of holds
/// something other than an object.
pub fn apply_user_patch(root: &mut Value, patch: &UserSettingsPatch) -> Result<PatchApplication, DocumentError> {
    let object = root.as_object_mut().ok_or(DocumentError::NotAnObject(SETTINGS_FILE))?;
    let mut application = PatchApplication::default();

    if let Some(preference) = &patch.model_preference {
        application.changed |= put_model_preference(object, preference)?;
    }
    if let Some(provider) = patch.provider {
        application.changed |= put_string(object, "provider", &provider_label(provider));
    }
    if let Some(mode) = patch.permission_mode {
        application.changed |= put_string(object, "permission_mode", config_permission_mode_label(mode));
    }
    match patch.credential_source {
        CredentialSourcePatch::Unchanged => {}
        CredentialSourcePatch::Set(source) => {
            application.changed |= put_string(object, "credential_source", source.label());
        }
        CredentialSourcePatch::Clear => {
            application.changed |= object.shift_remove("credential_source").is_some();
        }
    }
    if let Some(acknowledged) = patch.yolo_acknowledged {
        application.changed |= put_bool(object, "yolo_acknowledged", acknowledged);
    }
    if let Some(effort) = &patch.effort {
        application.changed |= put_string(object, "effort", effort.label());
    }
    if let Some(fast_mode) = patch.fast_mode {
        application.changed |= put_bool(object, "fast_mode", fast_mode);
    }
    if patch.model_preference.is_some() && patch.fast_mode.is_some() {
        application.changed |= put_bool(object, "fast_mode_model_bound", true);
    } else if (patch.model_preference.is_some() || patch.fast_mode.is_some())
        && object.contains_key("fast_mode_model_bound")
    {
        application.changed |= object.shift_remove("fast_mode_model_bound").is_some();
    }
    if let Some(categories) = patch.slash_menu_categories {
        application.changed |= put_bool(object, "slash_menu_categories", categories);
    }
    if let Some(collapse) = patch.collapse_tool_calls {
        application.changed |= put_bool(object, "collapse_tool_calls", collapse);
    }
    if let Some(channel) = patch.update_channel {
        application.changed |= put_string(object, "update_channel", channel.label());
    }
    if let Some(scrollback) = patch.startup_scrollback {
        application.changed |= put_bool(object, "startup_scrollback", scrollback);
    }
    if let Some(session_titles) = patch.session_titles {
        application.changed |= put_bool(object, "session_titles", session_titles);
    }

    if let Some(enabled) = patch.prompt_history_enabled {
        let prompt_history = nested_object(object, PROMPT_HISTORY_KEY)?;
        application.changed |= put_bool(prompt_history, "enabled", enabled);
    }
    if let Some(item) = patch.statusline_item {
        application.changed |=
            put_canonical_bool(object, "status_line", STATUSLINE_KEY, item.item.label(), item.enabled)?;
    }
    for (key, enabled) in [
        ("turn_end", patch.notification_turn_end),
        ("attention_required", patch.notification_attention_required),
        ("max", patch.notification_max),
    ] {
        if let Some(enabled) = enabled {
            application.changed |= put_canonical_bool(object, "sound", NOTIFICATIONS_KEY, key, enabled)?;
        }
    }

    cleanup_legacy_workspace_preferences(object, patch, &mut application)?;
    Ok(application)
}

// Config file vocabulary can change without changing protocol mode tags.
fn config_permission_mode_label(mode: trogonai_harness_contracts::PermissionMode) -> &'static str {
    match mode {
        trogonai_harness_contracts::PermissionMode::Yolo => "full-access",
        _ => mode.label(),
    }
}

fn put_canonical_bool(
    object: &mut Map<String, Value>,
    canonical: &'static str,
    legacy: &'static str,
    child: &'static str,
    enabled: bool,
) -> Result<bool, DocumentError> {
    if let Some(previous) = object.get(legacy)
        && !previous.is_object()
    {
        return Err(DocumentError::NotAnObject(legacy));
    }
    let changed = put_bool(nested_object(object, canonical)?, child, enabled);
    let removed = object
        .get_mut(legacy)
        .and_then(Value::as_object_mut)
        .and_then(|previous| previous.shift_remove(child))
        .is_some();
    Ok(changed || removed)
}

/// One of the containers a settings file nests preferences in.
fn nested_object<'a>(
    object: &'a mut Map<String, Value>,
    key: &'static str,
) -> Result<&'a mut Map<String, Value>, DocumentError> {
    object
        .entry(key)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or(DocumentError::NotAnObject(key))
}

/// Stores `value` under `key`, and says whether that changed anything.
fn put_bool(object: &mut Map<String, Value>, key: &str, value: bool) -> bool {
    if object.get(key).and_then(Value::as_bool) == Some(value) {
        return false;
    }
    object.insert(key.to_owned(), Value::Bool(value));
    true
}

/// Retires the per-workspace copies of the preferences this change names.
///
/// Only the preferences the change is about are retired. A run that sets the
/// model has no business deciding what a workspace says about anything else,
/// and a person who never sets a preference again keeps their old value where
/// it is.
fn cleanup_legacy_workspace_preferences(
    root: &mut Map<String, Value>,
    patch: &UserSettingsPatch,
    application: &mut PatchApplication,
) -> Result<(), DocumentError> {
    if !root.contains_key(WORKSPACES_KEY) {
        return Ok(());
    }
    let retire_gateway_model = patch
        .model_preference
        .as_ref()
        .is_some_and(|preference| preference.provider == ProviderId::Gateway);
    let leaves = [
        ("model", UserPreferenceField::Model, retire_gateway_model),
        (
            "permission_mode",
            UserPreferenceField::PermissionMode,
            patch.permission_mode.is_some(),
        ),
        ("effort", UserPreferenceField::Effort, patch.effort.is_some()),
        ("fast_mode", UserPreferenceField::FastMode, patch.fast_mode.is_some()),
        (
            "slash_menu_categories",
            UserPreferenceField::SlashMenuCategories,
            patch.slash_menu_categories.is_some(),
        ),
        (
            "collapse_tool_calls",
            UserPreferenceField::CollapseToolCalls,
            patch.collapse_tool_calls.is_some(),
        ),
        (
            "update_channel",
            UserPreferenceField::UpdateChannel,
            patch.update_channel.is_some(),
        ),
        (
            "startup_scrollback",
            UserPreferenceField::StartupScrollback,
            patch.startup_scrollback.is_some(),
        ),
        (
            "session_titles",
            UserPreferenceField::SessionTitles,
            patch.session_titles.is_some(),
        ),
    ];

    let container_emptied = {
        let workspaces = root
            .get_mut(WORKSPACES_KEY)
            .and_then(Value::as_object_mut)
            .ok_or(DocumentError::NotAnObject(WORKSPACES_KEY))?;
        let mut emptied: Vec<String> = Vec::new();
        for (workspace_root, value) in workspaces.iter_mut() {
            let Some(section) = value.as_object_mut() else {
                continue;
            };
            let removed_before = application.legacy_fields_removed;
            for (key, field, wanted) in leaves {
                if wanted {
                    remove_legacy_leaf(section, key, field, application);
                }
            }
            if (patch.model_preference.is_some() || patch.fast_mode.is_some())
                && section.shift_remove("fast_mode_model_bound").is_some()
            {
                application.legacy_fields_removed += 1;
            }
            if patch.prompt_history_enabled.is_some() {
                remove_legacy_nested_leaf(
                    section,
                    PROMPT_HISTORY_KEY,
                    "enabled",
                    UserPreferenceField::PromptHistoryEnabled,
                    application,
                );
            }
            if let Some(item) = patch.statusline_item
                && let Some(field) = statusline_field(item.item)
            {
                remove_legacy_nested_leaf(section, STATUSLINE_KEY, item.item.label(), field, application);
            }
            if application.legacy_fields_removed != removed_before {
                application.legacy_workspaces_changed += 1;
                if section.is_empty() {
                    emptied.push(workspace_root.clone());
                }
            }
        }
        for workspace_root in emptied {
            workspaces.shift_remove(&workspace_root);
        }
        workspaces.is_empty()
    };
    if container_emptied {
        root.shift_remove(WORKSPACES_KEY);
    }
    Ok(())
}

/// Drops the two presentation settings the runtime no longer offers, wherever a file
/// still states them.
///
/// They are removed rather than ignored so a file stops carrying a value
/// nothing reads once anything else about it changes.
#[must_use]
pub fn remove_retired_presentation_settings(root: &mut Value) -> bool {
    const RETIRED: [&str; 2] = ["input_appearance", "maxxing_mode"];
    let Some(object) = root.as_object_mut() else {
        return false;
    };
    let mut removed = false;
    for key in RETIRED {
        removed |= object.shift_remove(key).is_some();
    }
    if let Some(workspaces) = object.get_mut(WORKSPACES_KEY).and_then(Value::as_object_mut) {
        for section in workspaces.values_mut() {
            if let Some(section) = section.as_object_mut() {
                for key in RETIRED {
                    removed |= section.shift_remove(key).is_some();
                }
            }
        }
    }
    removed
}

/// Which preference a statusline line is, for the lines that were ever stored
/// per workspace.
const fn statusline_field(item: StatuslineItem) -> Option<UserPreferenceField> {
    match item {
        StatuslineItem::Context => Some(UserPreferenceField::StatuslineContext),
        StatuslineItem::Session => Some(UserPreferenceField::StatuslineSession),
        StatuslineItem::Workspace | StatuslineItem::Plan => None,
    }
}

/// Retires one per-workspace copy of a preference.
fn remove_legacy_leaf(
    section: &mut Map<String, Value>,
    key: &str,
    field: UserPreferenceField,
    application: &mut PatchApplication,
) {
    if section.shift_remove(key).is_none() {
        return;
    }
    application.changed = true;
    application.legacy_fields_removed += 1;
    application.migration_fields.insert(field);
}

/// Retires one per-workspace copy of a preference stored inside a container.
///
/// A container that was only there to hold the retired value goes with it, and
/// a container holding something else keeps whatever that is.
fn remove_legacy_nested_leaf(
    section: &mut Map<String, Value>,
    container_key: &str,
    leaf_key: &str,
    field: UserPreferenceField,
    application: &mut PatchApplication,
) {
    let Some(container) = section.get_mut(container_key).and_then(Value::as_object_mut) else {
        return;
    };
    if container.shift_remove(leaf_key).is_none() {
        return;
    }
    if container.is_empty() {
        section.shift_remove(container_key);
    }
    application.changed = true;
    application.legacy_fields_removed += 1;
    application.migration_fields.insert(field);
}

/// Applies a change to the directories one workspace may also reach.
///
/// The saved list is spellings, not identities: a directory is written down as
/// the person typed it, and what that spelling resolves to can change under the runtime
/// between one run and the next. So the caller says what it saw when it looked,
/// and the merge works in identities while writing spellings back. An entry
/// whose spelling the caller never saw is left exactly as it is, because
/// another runtime may have written it since, and it still takes up room.
///
/// # Errors
///
/// Returns [`DocumentError`] when a key the runtime stores settings inside of holds
/// something other than what it stores settings in, or when the change would
/// leave the workspace with more directories than the runtime tracks.
pub fn apply_workspace_directory_mutation(
    root: &mut Value,
    mutation: &WorkspaceDirectoryMutation,
) -> Result<PatchApplication, DocumentError> {
    let key = mutation.workspace_root().as_str();
    let workspace = workspace_object(root, key)?;
    let changed = apply_directory_patch(workspace, mutation)?;
    remove_workspace_if_empty(root, key);
    Ok(PatchApplication {
        changed,
        ..PatchApplication::default()
    })
}

/// Applies a change to which workspace MCP servers are trusted.
///
/// # Errors
///
/// Returns [`DocumentError`] when a key the runtime stores settings inside of holds
/// something other than what it stores settings in, or when the saved choices
/// cannot be read.
pub fn apply_project_mcp_mutation(
    root: &mut Value,
    mutation: &ProjectMcpMutation,
) -> Result<PatchApplication, DocumentError> {
    let workspace_key = mutation.workspace_root().as_str();
    let existing_workspace = root
        .as_object()
        .and_then(|object| object.get(WORKSPACES_KEY))
        .and_then(Value::as_object)
        .and_then(|workspaces| workspaces.get(workspace_key));

    let mut diagnostics = Vec::new();
    let current = parse_choices(existing_workspace, &mut diagnostics)
        .map_err(|_| DocumentError::NotAnObject("saved project MCP choices"))?;
    let transition = apply_action(&current, mutation.action().clone());

    let workspace = workspace_object(root, workspace_key)?;
    let mut changed = false;
    if transition.choices.approved.is_empty() {
        changed |= workspace.shift_remove(ENABLED_SERVERS_KEY).is_some();
    } else {
        changed |= put_owned_string_array(workspace, ENABLED_SERVERS_KEY, &transition.choices.approved);
    }
    if transition.choices.rejected.is_empty() {
        changed |= workspace.shift_remove(DISABLED_SERVERS_KEY).is_some();
    } else {
        changed |= put_owned_string_array(workspace, DISABLED_SERVERS_KEY, &transition.choices.rejected);
    }
    if transition.choices.enable_all {
        changed |= put_bool(workspace, ENABLE_ALL_KEY, true);
    } else {
        changed |= workspace.shift_remove(ENABLE_ALL_KEY).is_some();
    }
    remove_workspace_if_empty(root, workspace_key);
    Ok(PatchApplication {
        changed,
        authority_reduced: transition.authority_reduced,
        ..PatchApplication::default()
    })
}

/// Stores `values` under `key`, and says whether that changed anything.
fn put_owned_string_array(object: &mut Map<String, Value>, key: &str, values: &[String]) -> bool {
    let borrowed = values.iter().map(String::as_str).collect::<Vec<_>>();
    put_string_array(object, key, &borrowed)
}

/// Applies a directory change inside one workspace section.
fn apply_directory_patch(
    workspace: &mut Map<String, Value>,
    mutation: &WorkspaceDirectoryMutation,
) -> Result<bool, DocumentError> {
    let observed = mutation.observed_sources();
    match mutation.patch() {
        WorkspaceDirectoryPatch::Clear => Ok(workspace.shift_remove(DIRECTORIES_KEY).is_some()),
        WorkspaceDirectoryPatch::Add(added) => {
            let unseen = unseen_workspace_sources(workspace, observed)?;
            add_workspace_directory(workspace, mutation, &unseen, added.as_str())
        }
        WorkspaceDirectoryPatch::Remove(removed) => {
            let unseen = unseen_workspace_sources(workspace, observed)?;
            remove_workspace_directory(workspace, observed, &unseen, removed.as_str())
        }
    }
}

/// Adds one directory, compacting the aliases of the ones already saved.
///
/// The compaction is what makes room: a list holding four spellings of one
/// directory is holding one directory, and capacity is about directories.
fn add_workspace_directory(
    workspace: &mut Map<String, Value>,
    mutation: &WorkspaceDirectoryMutation,
    unseen: &[String],
    added: &str,
) -> Result<bool, DocumentError> {
    let observed = mutation.observed_sources();
    let mut changed = false;
    let mut identities: Vec<&str> = Vec::new();
    let mut already_saved = unseen.iter().any(|entry| entry == added);

    if let Some(directories) = workspace.get_mut(DIRECTORIES_KEY).and_then(Value::as_array_mut) {
        let mut index = 0;
        while index < directories.len() {
            let entry = directory_entry(directories, index)?;
            let Some(source) = observed_workspace_source(observed, &entry) else {
                index += 1;
                continue;
            };
            let identity = identity_str(source);
            already_saved = already_saved || identity == added;
            if unseen.iter().any(|seen| seen == identity) || identities.contains(&identity) {
                directories.remove(index);
                changed = true;
                continue;
            }
            identities.push(identity);
            if entry != identity {
                directories[index] = Value::String(identity.to_owned());
                changed = true;
            }
            index += 1;
        }
    }

    for directory in mutation.command_line_directories() {
        let identity = directory.as_str();
        if unseen.iter().any(|seen| seen == identity) || identities.contains(&identity) {
            continue;
        }
        identities.push(identity);
    }
    if !already_saved && !identities.contains(&added) {
        identities.push(added);
    }
    if identities.len() + unseen.len() > MAX_ADDITIONAL_DIRECTORIES {
        return Err(DocumentError::TooManyDirectories);
    }
    if already_saved {
        return Ok(changed);
    }

    match workspace.get_mut(DIRECTORIES_KEY).and_then(Value::as_array_mut) {
        Some(directories) => directories.push(Value::String(added.to_owned())),
        None => {
            workspace.insert(
                DIRECTORIES_KEY.to_owned(),
                Value::Array(vec![Value::String(added.to_owned())]),
            );
        }
    }
    Ok(true)
}

/// Withdraws one directory, by identity rather than by spelling.
fn remove_workspace_directory(
    workspace: &mut Map<String, Value>,
    observed: &[SavedSource],
    unseen: &[String],
    removed: &str,
) -> Result<bool, DocumentError> {
    if !observed.iter().any(|source| identity_str(source) == removed) {
        return Ok(false);
    }
    let Some(directories) = workspace.get_mut(DIRECTORIES_KEY).and_then(Value::as_array_mut) else {
        return Ok(false);
    };

    let mut changed = false;
    let mut survivors: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < directories.len() {
        let entry = directory_entry(directories, index)?;
        let Some(source) = observed_workspace_source(observed, &entry) else {
            if entry == removed {
                directories.remove(index);
                changed = true;
                continue;
            }
            index += 1;
            continue;
        };
        let identity = identity_str(source);
        if identity == removed || unseen.iter().any(|seen| seen == identity) || survivors.contains(&identity) {
            directories.remove(index);
            changed = true;
            continue;
        }
        survivors.push(identity);
        if entry != identity {
            directories[index] = Value::String(identity.to_owned());
            changed = true;
        }
        index += 1;
    }

    if directories.is_empty() {
        workspace.shift_remove(DIRECTORIES_KEY);
    }
    Ok(changed)
}

/// The saved spellings the caller did not see when it looked.
///
/// These are left alone and still counted. Another runtime may have written one
/// since the caller looked, and dropping it because this run cannot account for
/// it is how a person loses a directory they just added somewhere else.
fn unseen_workspace_sources(
    workspace: &Map<String, Value>,
    observed: &[SavedSource],
) -> Result<Vec<String>, DocumentError> {
    let Some(value) = workspace.get(DIRECTORIES_KEY) else {
        return Ok(Vec::new());
    };
    let Some(directories) = value.as_array() else {
        return Err(DocumentError::NotADirectoryList);
    };
    let mut unseen = Vec::new();
    for entry in directories {
        let Some(entry) = entry.as_str() else {
            return Err(DocumentError::NotADirectoryList);
        };
        if observed_workspace_source(observed, entry).is_none() {
            unseen.push(entry.to_owned());
        }
    }
    Ok(unseen)
}

/// One saved spelling, as text the runtime can compare.
fn directory_entry(directories: &[Value], index: usize) -> Result<String, DocumentError> {
    directories[index]
        .as_str()
        .map(str::to_owned)
        .ok_or(DocumentError::NotADirectoryList)
}

/// What the caller saw this spelling resolve to, if it saw it at all.
fn observed_workspace_source<'a>(observed: &'a [SavedSource], source_path: &str) -> Option<&'a SavedSource> {
    observed.iter().find(|source| source.source() == Path::new(source_path))
}

/// What a saved source resolved to, as text.
fn identity_str(source: &SavedSource) -> &str {
    source.identity().as_path().to_str().expect(PATH_WAS_CHECKED)
}

/// The bytes a settings document is saved as.
///
/// Keys keep the order the document holds them in, and the file ends in a newline because it is
/// a text file people open.
#[must_use]
pub fn render_document(root: &Value) -> String {
    let mut rendered = String::new();
    write_json_value(&mut rendered, root);
    rendered.push('\n');
    rendered
}

/// Writes one value, compactly, in the order the document holds it.
fn write_json_value(rendered: &mut String, value: &Value) {
    match value {
        Value::Null | Value::Bool(_) | Value::String(_) => {
            write!(rendered, "{value}").expect(WRITE_CANNOT_FAIL);
        }
        Value::Number(number) => write_json_number(rendered, number),
        Value::Array(items) => {
            rendered.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    rendered.push(',');
                }
                write_json_value(rendered, item);
            }
            rendered.push(']');
        }
        Value::Object(entries) => {
            rendered.push('{');
            for (index, (key, entry)) in entries.iter().enumerate() {
                if index > 0 {
                    rendered.push(',');
                }
                write_json_key(rendered, key);
                rendered.push(':');
                write_json_value(rendered, entry);
            }
            rendered.push('}');
        }
    }
}

fn write_json_number(rendered: &mut String, number: &Number) {
    if let Some(float) = number.as_f64()
        && number.is_f64()
    {
        write!(rendered, "{float}").expect(WRITE_CANNOT_FAIL);
        return;
    }
    write!(rendered, "{number}").expect(WRITE_CANNOT_FAIL);
}

/// Writes a key as a JSON string.
fn write_json_key(rendered: &mut String, key: &str) {
    let quoted = serde_json::to_string(key).expect("text always renders as a JSON string");
    rendered.push_str(&quoted);
}

#[cfg(test)]
mod tests;
