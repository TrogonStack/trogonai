//! What the commands a session answers to do, and what they say back.

use std::fmt::Write as _;

use async_trait::async_trait;
use trogonai_harness_config::{
    CommitAttempt, CommitOutcome, ConfigDiagnosticCause, ConfigSource, DetailedSettings, ModelPreferencePatch,
    PermissionMutation, PermissionPatch, PermissionScope, SettingsModel, SourcedSetting, UserSettingsPatch,
};
use trogonai_harness_contracts::{PermissionAction, PermissionMode};
use trogonai_harness_host::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_output::StatusSnapshot;
use trogonai_harness_permissions::{PermissionRule, PermissionRuleSet, PermissionsSnapshot};
use trogonai_harness_text::menu_query::{Query, model_rank};
use trogonai_harness_types::{ModelId, NoticeTone, ProviderId, ReasoningEffort, SemanticNotice, SessionId};

use crate::allowlist::{
    AllowlistTarget, AllowlistView, PERMISSIONS_USAGE, allowlist_change_notice, allowlist_reset_scope_label,
    has_allowlist_rules, parse_allowlist_reset_scope, parse_allowlist_target, parse_allowlist_view,
    permission_shadow_label, split_first_word, write_allowlist_rule_groups,
};
use crate::info_panel::{InfoPanel, InfoPanelRow};
use crate::settings_notice::{
    CommitAnnouncement, CommitReport, ReportedFailure, ResolutionFailure, RuntimeChange, user_settings_commit_notice,
    user_settings_commit_unknown_source_notice, user_settings_failure_notice,
};

mod constants;
use constants::{CONFIG_SCOPE, PERMISSIONS_MODE_HINT, SESSION_SCOPE, WRITE_CANNOT_FAIL};

/// Whether a change says so out loud.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Announcement {
    /// Say what changed.
    Announce,
    /// Change it without a word, because the caller says it instead.
    Silent,
}

impl Announcement {
    /// Whether the routine "saved" line is left to this change to say.
    ///
    /// A change that announces its own new state does not also want the line
    /// saying the settings file took it; a change that says nothing does.
    const fn commit(self) -> CommitAnnouncement {
        match self {
            Self::Announce => CommitAnnouncement::OnlyWarnings,
            Self::Silent => CommitAnnouncement::Saved,
        }
    }
}

/// Whether a change outlives the session that made it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Persistence {
    /// Write it to the person's own settings as well.
    Persist,
    /// Change this session only, because the caller writes one settings entry
    /// covering several changes at the end.
    ThisSessionOnly,
}

/// What a model can be asked for.
///
/// The first is a `len() == 0` check on a list nothing else counts, so it is the answer rather
/// than the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModelAbilities {
    /// Whether this model offers effort levels to choose between.
    pub offers_effort_levels: bool,
    /// Whether it can be asked for faster inference.
    pub supports_fast_mode: bool,
}

/// What saving a preference came to, in both places it is saved.
///
/// Those two are already one value here, which leaves the settings file's answer and the
/// session record's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreferenceCommit {
    /// What the settings file made of it.
    pub settings: CommitAttempt,
    /// Why the session's own record did not take it, when it did not.
    pub session_error: Option<ReportedFailure>,
}

/// The session these commands read and change.
///
/// Naming the questions is the same substitution without the reflection, and it is what lets a
/// crate holding no session at all decide what a session command does.
#[async_trait]
pub trait SessionCommandHost: Send + Sync {
    /// The model a turn would go to.
    fn model(&self) -> &SettingsModel;

    /// Whether faster inference is being asked for.
    fn fast_mode(&self) -> bool;

    /// What this session confirms before acting.
    fn permission_mode(&self) -> PermissionMode;

    /// The directory a turn is rooted at.
    fn workspace_root(&self) -> &trogonai_harness_config::DurablePath;

    /// How many steps a turn is allowed.
    fn agent_step_limit(&self) -> usize;

    /// The stored rules in force this session.
    fn permission_rules(&self) -> &PermissionRuleSet;

    /// What this session currently says about permissions, ready to be shown.
    fn permissions_snapshot(&self) -> PermissionsSnapshot<'_>;

    /// What `model` can be asked for.
    fn abilities(&self, model: &SettingsModel) -> ModelAbilities;

    /// Whether a response is being streamed right now.
    fn responding(&self) -> bool;

    /// Whether `name` is a tool this session advertises.
    fn is_registered_tool(&self, name: &str) -> bool;

    /// Where this session records what it did.
    fn tracer(&self) -> &Tracer;

    /// Runs turns from here on against `model`.
    ///
    /// All four are one session running on a different model.
    fn set_model(&mut self, model: &SettingsModel);

    /// Asks the model to think this hard from here on.
    fn set_effort(&mut self, effort: ReasoningEffort);

    /// Asks for faster inference, or stops asking.
    fn set_fast_mode(&mut self, enabled: bool);

    /// Remembers typed prompts between sessions, or stops remembering them.
    fn set_prompt_history(&mut self, enabled: bool);

    /// Confirms this much before acting from here on.
    fn set_permission_mode(&mut self, mode: PermissionMode);

    /// Returns to asking, and forgets what this session approved.
    fn reset_permissions(&mut self);

    /// Enforces these rules from here on.
    fn replace_permission_rules(&mut self, rules: PermissionRuleSet);

    /// Says something happened, for a session that makes a sound.
    fn play_interaction_sound(&mut self);

    /// The models this session already knows of, without asking anybody.
    async fn cached_model_ids(&self) -> Option<Vec<SettingsModel>>;

    /// The models the provider lists, asked for now.
    ///
    /// Answering with nothing means the runtime could not ask, which is why the
    /// reference falls back to the name that was typed.
    async fn fetch_model_ids(&self) -> Option<Vec<SettingsModel>>;

    /// The settings as they stand, read back after any change.
    ///
    /// # Errors
    ///
    /// Returns the name of what stopped the read.
    async fn read_settings(&self) -> Result<DetailedSettings, ReportedFailure>;

    /// Changes the stored permission rules.
    ///
    /// # Errors
    ///
    /// Returns the name of what stopped the write.
    async fn change_permissions(&mut self, mutation: PermissionMutation) -> Result<CommitOutcome, ReportedFailure>;

    /// Writes preferences to the person's own settings and to this session.
    async fn save_preferences(&mut self, patch: UserSettingsPatch) -> PreferenceCommit;
}

/// What `/status` says.
///
/// Here the gathering is the caller's, because every one of those facts belongs to something
/// this crate does not hold, and what is left is the one decision: a status reaches a session
/// as a neutral notice under its own topic.
#[must_use]
pub fn show_status(status: &StatusSnapshot<'_>) -> SemanticNotice {
    SemanticNotice::new("status", NoticeTone::Neutral, status.render_interactive_body())
}

/// Whether the session `/status` is looking at has a log on disk yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionRecord<'a> {
    /// The log is on disk, so `trogonai-agent --resume` accepts this id.
    Saved(&'a SessionId),
    /// The session exists but nothing has been written for it.
    NotSavedYet(&'a SessionId),
    /// This shell cannot save sessions.
    Unavailable,
}

/// The panel `/status` opens: the session first, then the facts a status says.
#[must_use]
pub fn status_panel(record: SessionRecord<'_>, status: &StatusSnapshot<'_>) -> InfoPanel {
    let session = match record {
        SessionRecord::Saved(id) => format!("{id} (saved)"),
        SessionRecord::NotSavedYet(id) => format!("{id} (not saved yet)"),
        SessionRecord::Unavailable => "none".to_owned(),
    };
    let mut rows = vec![InfoPanelRow::text("Session", session)];
    rows.extend(
        status
            .interactive_facts()
            .into_iter()
            .map(|(name, value)| InfoPanelRow::text(fact_label(&name), value)),
    );
    InfoPanel::new("Status", rows)
}

fn fact_label(name: &str) -> String {
    let mut label = name.replace('_', " ");
    if let Some(first) = label.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    label
}

/// What `/settings` does and says.
pub async fn handle_settings(host: &mut dyn SessionCommandHost, rest: &str) -> Vec<SemanticNotice> {
    let trimmed = trim_blanks(rest);
    if trimmed.is_empty() {
        return settings_status(&*host).await;
    }

    let Some((word, tail)) = split_first_word(trimmed) else {
        return vec![settings_usage()];
    };
    if !word.eq_ignore_ascii_case("startup-scrollback") {
        return vec![settings_usage()];
    }

    if let Some((value, extra)) = split_first_word(tail) {
        if !extra.is_empty() {
            return vec![settings_usage()];
        }
        if value.eq_ignore_ascii_case("on") {
            return save_startup_scrollback(host, true).await;
        }
        if value.eq_ignore_ascii_case("off") {
            return save_startup_scrollback(host, false).await;
        }
        return vec![settings_usage()];
    }

    let current = match host.read_settings().await {
        Ok(detailed) => startup_scrollback(&detailed),
        Err(failure) => return vec![settings_load_error(failure)],
    };
    save_startup_scrollback(host, !current).await
}

/// What `/model` does and says.
pub async fn handle_model(host: &mut dyn SessionCommandHost, query: &str) -> Vec<SemanticNotice> {
    if query.is_empty() {
        return vec![SemanticNotice::new("model", NoticeTone::Neutral, host.model().as_str())];
    }

    let Some(resolved) = resolve_model_query(&*host, query).await else {
        return vec![SemanticNotice::new(
            "model",
            NoticeTone::Error,
            format!("not a usable model name: \"{query}\""),
        )];
    };
    set_resolved_model(host, &resolved).await
}

/// What `/permissions` does and says.
#[must_use]
pub fn handle_permissions(host: &mut dyn SessionCommandHost, rest: &str) -> Vec<SemanticNotice> {
    if rest.is_empty() {
        return permissions_status(&*host);
    }

    let rest = match PermissionMode::parse(rest) {
        Some(mode) => mode.label(),
        None => rest,
    };
    for (word, mode, tone) in [
        ("ask", PermissionMode::Ask, NoticeTone::Neutral),
        ("auto", PermissionMode::Auto, NoticeTone::Neutral),
        ("yolo", PermissionMode::Yolo, NoticeTone::Warning),
    ] {
        if rest.eq_ignore_ascii_case(word) {
            host.set_permission_mode(mode);
            return vec![SemanticNotice::new("permissions", tone, format!("mode set to {word}"))];
        }
    }

    if rest.eq_ignore_ascii_case("reset") {
        host.reset_permissions();
        return vec![SemanticNotice::new(
            "permissions",
            NoticeTone::Neutral,
            "permissions reset to ask, session grants cleared",
        )];
    }

    vec![SemanticNotice::new("", NoticeTone::Error, PERMISSIONS_USAGE)]
}

/// What `/allowlist` does and says.
pub async fn handle_allowlist(host: &mut dyn SessionCommandHost, rest: &str) -> Vec<SemanticNotice> {
    let trimmed = trim_blanks(rest);
    if trimmed.is_empty() {
        return allowlist_status(host, AllowlistView::Effective).await;
    }

    let Some((word, tail)) = split_first_word(trimmed) else {
        return vec![allowlist_usage()];
    };
    if word.eq_ignore_ascii_case("view") {
        let Some(view) = parse_allowlist_view(tail) else {
            return vec![allowlist_usage()];
        };
        return allowlist_status(host, view).await;
    }

    let mut scope = PermissionScope::Local(host.workspace_root().clone());
    let mut action = (word, tail);
    if word.eq_ignore_ascii_case("user") || word.eq_ignore_ascii_case("local") {
        if word.eq_ignore_ascii_case("user") {
            scope = PermissionScope::User;
        }
        let Some(next) = split_first_word(tail) else {
            return vec![allowlist_usage()];
        };
        action = next;
    }

    if action.0.eq_ignore_ascii_case("add") {
        return allowlist_add(host, &scope, action.1).await;
    }
    if action.0.eq_ignore_ascii_case("remove") {
        return allowlist_remove(host, &scope, action.1).await;
    }
    if action.0.eq_ignore_ascii_case("reset") {
        return allowlist_reset(host, &scope, action.1).await;
    }

    vec![allowlist_usage()]
}

/// What `/history` does and says.
pub async fn handle_history(host: &mut dyn SessionCommandHost, rest: &str) -> Vec<SemanticNotice> {
    let trimmed = trim_blanks(rest);

    if trimmed.eq_ignore_ascii_case("off") {
        host.set_prompt_history(false);
        return history_preference(host, false, RuntimeChange::Applied).await;
    }

    if trimmed.eq_ignore_ascii_case("on") {
        return history_preference(host, true, RuntimeChange::NotApplied).await;
    }

    vec![SemanticNotice::new(
        "history",
        NoticeTone::Error,
        "prompt history options: on, off",
    )]
}

/// What `/fast` does and says.
pub async fn toggle_fast(host: &mut dyn SessionCommandHost) -> Vec<SemanticNotice> {
    let model = host.model().clone();
    toggle_fast_for_model(host, &model).await
}

/// Capability evidence for the current model's reasoning control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffortAvailability {
    /// The model catalog is still being fetched.
    Loading,
    /// No authoritative current-model catalog entry is available.
    Unavailable,
    /// Default followed by the exact declared levels, or empty for no levels.
    Ready(Vec<ReasoningEffort>),
}

/// The validated action requested by `/effort`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffortRequest {
    /// Show the current model's declared choices.
    Menu {
        /// The model in use, independent of any staged model choice.
        model: ModelId,
        /// Choices in capability order.
        options: Vec<ReasoningEffort>,
        /// The level in use when the menu opens.
        current: ReasoningEffort,
    },
    /// Change only the reasoning preference.
    Apply(ReasoningEffort),
    /// Explain why no change can be made.
    Notice(SemanticNotice),
}

/// Validates a current-model effort command against exact capability names.
#[must_use]
pub fn effort_request(
    model: ModelId,
    current: ReasoningEffort,
    availability: EffortAvailability,
    level: &str,
) -> EffortRequest {
    let options = match availability {
        EffortAvailability::Ready(options) if !options.is_empty() => options,
        other => {
            let message = match other {
                EffortAvailability::Loading => {
                    format!("levels for {model} are still loading; try /effort again in a moment")
                }
                EffortAvailability::Unavailable => {
                    format!("levels for {model} are unavailable; try /effort again in a moment")
                }
                EffortAvailability::Ready(_) => format!("{model} has no levels to choose from"),
            };
            return EffortRequest::Notice(SemanticNotice::new("effort", NoticeTone::Neutral, message));
        }
    };
    let level = level.trim();
    if level.is_empty() {
        return EffortRequest::Menu {
            model,
            options,
            current,
        };
    }
    if let Some(effort) = options.iter().find(|effort| effort.display_label() == level) {
        return EffortRequest::Apply(effort.clone());
    }
    let offered = options
        .iter()
        .map(ReasoningEffort::display_label)
        .collect::<Vec<_>>()
        .join(", ");
    EffortRequest::Notice(SemanticNotice::new(
        "effort",
        NoticeTone::Neutral,
        format!("levels for {model}: {offered}"),
    ))
}

/// Runs turns at this effort from here on, and writes it down.
pub async fn select_effort_from_settings(
    host: &mut dyn SessionCommandHost,
    effort: ReasoningEffort,
) -> Vec<SemanticNotice> {
    apply_effort(host, effort, Persistence::Persist).await
}

/// Switches to a model chosen from the catalog, leaving effort and speed alone.
///
/// The name came off a catalog row, so it is used as is rather than matched
/// against another catalog the way typed text is.
pub async fn select_catalog_model(host: &mut dyn SessionCommandHost, model: &SettingsModel) -> Vec<SemanticNotice> {
    set_resolved_model(host, model).await
}

/// Takes a whole choice of model, effort and speed at once.
///
/// One settings entry covers all three, because a person who picked them
/// together did not make three separate changes.
pub async fn select_model_from_picker(
    host: &mut dyn SessionCommandHost,
    model: &SettingsModel,
    effort: ReasoningEffort,
    fast_mode: bool,
) -> Vec<SemanticNotice> {
    let mut notices = set_resolved_model_runtime(host, model);
    let mut patch = UserSettingsPatch {
        model_preference: Some(ModelPreferencePatch {
            provider: ProviderId::Gateway,
            model: model.clone(),
        }),
        ..UserSettingsPatch::default()
    };

    let abilities = host.abilities(model);
    if abilities.offers_effort_levels {
        notices.extend(apply_effort(host, effort.clone(), Persistence::ThisSessionOnly).await);
        patch.effort = Some(effort);
    }
    if abilities.supports_fast_mode {
        notices.extend(apply_fast_mode(host, fast_mode, Announcement::Silent, Persistence::ThisSessionOnly).await);
        patch.fast_mode = Some(fast_mode);
    }

    notices.extend(persist_preference_targets(host, patch, "model picker", CommitAnnouncement::OnlyWarnings).await);
    notices
}

/// What `/settings` says when nothing was asked to change.
async fn settings_status(host: &dyn SessionCommandHost) -> Vec<SemanticNotice> {
    let detailed = match host.read_settings().await {
        Ok(detailed) => detailed,
        Err(failure) => return vec![settings_load_error(failure)],
    };

    let body = format!(
        "model: {}\nmodel_config_source: {}\npermission_mode: {}\nworkspace: {}\nstep_limit: {}\nstartup_scrollback: {}",
        host.model().as_str(),
        detailed.model_source().label(),
        host.permission_mode().label(),
        host.workspace_root().as_str(),
        host.agent_step_limit(),
        on_or_off(startup_scrollback(&detailed)),
    );
    vec![SemanticNotice::new("settings", NoticeTone::Neutral, body)]
}

/// Writes whether a new session replays what the last one showed.
async fn save_startup_scrollback(host: &mut dyn SessionCommandHost, enabled: bool) -> Vec<SemanticNotice> {
    let patch = UserSettingsPatch {
        startup_scrollback: Some(enabled),
        ..UserSettingsPatch::default()
    };
    let commit = host.save_preferences(patch.clone()).await;

    let outcome = match commit.settings {
        CommitAttempt::Failed(failure) => {
            return vec![user_settings_failure_notice(
                "startup-scrollback",
                &failure,
                RuntimeChange::NotApplied,
            )];
        }
        CommitAttempt::Answered(outcome) => outcome,
    };

    let report = commit_report(
        &*host,
        "startup-scrollback",
        &patch,
        &outcome,
        commit.session_error,
        CommitAnnouncement::OnlyWarnings,
    )
    .await;
    let sources = report.sources();
    let mut notices: Vec<SemanticNotice> = report.into_notice().into_iter().collect();

    let mut body = format!("startup_scrollback: {} ", on_or_off(enabled));
    match sources.map(|sources| sources.of(SourcedSetting::StartupScrollback)) {
        Some(ConfigSource::UserGlobal) => body.push_str("(applies on next launch)"),
        Some(other) => write!(body, "(saved user default; current source={})", other.label()).expect(WRITE_CANNOT_FAIL),
        None => body.push_str("(saved user default; next-launch source unknown)"),
    }
    notices.push(SemanticNotice::new("settings", NoticeTone::Neutral, body));
    notices
}

/// What `/settings` says when it cannot make sense of what was typed.
fn settings_usage() -> SemanticNotice {
    SemanticNotice::new("", NoticeTone::Error, "usage: /settings [startup-scrollback [on|off]]")
}

/// What is said when the settings cannot be read at all.
fn settings_load_error(failure: ReportedFailure) -> SemanticNotice {
    SemanticNotice::new(
        "settings",
        NoticeTone::Error,
        format!("Failed to load settings: {failure}"),
    )
}

/// What `/allowlist` says when it cannot make sense of what was typed.
fn allowlist_usage() -> SemanticNotice {
    SemanticNotice::new(
        "",
        NoticeTone::Error,
        "usage: /allowlist [view [effective|local|user]|[local|user] add|remove|reset ...]",
    )
}

/// The line a half-written `/allowlist add` or `remove` is answered with.
fn allowlist_target_usage(verb: &str) -> SemanticNotice {
    SemanticNotice::new(
        "",
        NoticeTone::Error,
        format!("usage: /allowlist {verb} [command|tool|url|web-fetch-domain] <pattern>"),
    )
}

/// Stores one rule.
async fn allowlist_add(host: &mut dyn SessionCommandHost, scope: &PermissionScope, raw: &str) -> Vec<SemanticNotice> {
    let Some(target) = parse_allowlist_target(raw, |name| host.is_registered_tool(name)) else {
        return vec![allowlist_target_usage("add")];
    };

    let mutation = PermissionMutation {
        scope: scope.clone(),
        patch: PermissionPatch::Add(PermissionRule::new(
            target.category.clone(),
            target.pattern.clone(),
            PermissionAction::Allow,
        )),
    };
    if let Err(failure) = host.change_permissions(mutation).await {
        return vec![allowlist_write_failure(&*host, "add", scope, failure)];
    }

    finish_allowlist_mutation(host, scope, "added", &target).await
}

/// Drops one rule.
async fn allowlist_remove(
    host: &mut dyn SessionCommandHost,
    scope: &PermissionScope,
    raw: &str,
) -> Vec<SemanticNotice> {
    let Some(target) = parse_allowlist_target(raw, |name| host.is_registered_tool(name)) else {
        return vec![allowlist_target_usage("remove")];
    };

    let mutation = PermissionMutation {
        scope: scope.clone(),
        patch: PermissionPatch::Remove {
            category: target.category.clone().into(),
            pattern: target.pattern.clone().into(),
        },
    };
    let outcome = match host.change_permissions(mutation).await {
        Ok(outcome) => outcome,
        Err(failure) => return vec![allowlist_write_failure(&*host, "remove", scope, failure)],
    };

    if outcome == CommitOutcome::Unchanged {
        return vec![SemanticNotice::new(
            "allowlist",
            NoticeTone::Neutral,
            allowlist_change_notice("no matching rule for", &target, scope, ""),
        )];
    }

    finish_allowlist_mutation(host, scope, "removed", &target).await
}

/// Drops everything a scope covers.
async fn allowlist_reset(host: &mut dyn SessionCommandHost, scope: &PermissionScope, raw: &str) -> Vec<SemanticNotice> {
    let Some(reset_scope) = parse_allowlist_reset_scope(raw) else {
        return vec![SemanticNotice::new(
            "",
            NoticeTone::Error,
            "usage: /allowlist reset [commands|tools|urls|web-fetch-domains|all]",
        )];
    };

    let mutation = PermissionMutation {
        scope: scope.clone(),
        patch: PermissionPatch::Reset(reset_scope),
    };
    let outcome = match host.change_permissions(mutation).await {
        Ok(outcome) => outcome,
        Err(failure) => return vec![allowlist_write_failure(&*host, "reset", scope, failure)],
    };
    let removed = match &outcome {
        CommitOutcome::Unchanged => 0,
        CommitOutcome::Committed(committed) => committed.permission_rules_removed,
    };

    let opening = format!(
        "reset {}: removed {removed} rule{} (scope={})",
        allowlist_reset_scope_label(reset_scope),
        plural(removed),
        scope.settings_scope().label(),
    );

    let detailed = match reread(&*host).await {
        Ok(detailed) => detailed,
        Err(failure) => {
            return vec![SemanticNotice::new(
                "allowlist",
                NoticeTone::Warning,
                format!("{opening}; {}", reload_failed(failure)),
            )];
        }
    };
    replace_effective_permission_rules(host, &detailed);

    let mut body = opening;
    if let Some(shadow) = permission_shadow_label(&detailed.permission_sources, scope) {
        write!(body, "; user rules shadowed by {shadow}").expect(WRITE_CANNOT_FAIL);
    }
    vec![SemanticNotice::new("allowlist", NoticeTone::Neutral, body)]
}

/// What is said, and recorded, when the settings file refused the change.
fn allowlist_write_failure(
    host: &dyn SessionCommandHost,
    verb: &str,
    scope: &PermissionScope,
    failure: ReportedFailure,
) -> SemanticNotice {
    let scope_label = scope.settings_scope().label();
    trace_log!(
        host.tracer(),
        CONFIG_SCOPE,
        "allowlist {verb} failed scope={scope_label} err={failure}"
    );
    let verbed = match verb {
        "add" => "add rule to",
        "remove" => "remove rule from",
        _ => "reset rules in",
    };
    SemanticNotice::new(
        "allowlist",
        NoticeTone::Error,
        format!("failed to {verbed} settings (scope={scope_label}, error={failure})"),
    )
}

/// Reports a stored rule change once the settings have been read back.
async fn finish_allowlist_mutation(
    host: &mut dyn SessionCommandHost,
    scope: &PermissionScope,
    verb: &str,
    target: &AllowlistTarget,
) -> Vec<SemanticNotice> {
    let detailed = match reread(&*host).await {
        Ok(detailed) => detailed,
        Err(failure) => {
            return vec![SemanticNotice::new(
                "allowlist",
                NoticeTone::Warning,
                allowlist_change_notice(verb, target, scope, &reload_failed(failure)),
            )];
        }
    };
    replace_effective_permission_rules(host, &detailed);

    let detail = permission_shadow_label(&detailed.permission_sources, scope)
        .map(|shadow| format!("user rules shadowed by {shadow}"))
        .unwrap_or_default();
    vec![SemanticNotice::new(
        "allowlist",
        NoticeTone::Neutral,
        allowlist_change_notice(verb, target, scope, &detail),
    )]
}

/// What `/allowlist` shows when it is asked what is allowed.
async fn allowlist_status(host: &mut dyn SessionCommandHost, view: AllowlistView) -> Vec<SemanticNotice> {
    let detailed = match host.read_settings().await {
        Ok(detailed) => detailed,
        Err(failure) => return vec![settings_load_error(failure)],
    };
    for diagnostic in &detailed.diagnostics {
        let stopped = match diagnostic.cause() {
            ConfigDiagnosticCause::DurablePathUnsafe => ResolutionFailure::DurablePathUnsafe,
            ConfigDiagnosticCause::PrivateStatePermissionsUnsupported => {
                ResolutionFailure::PrivateStatePermissionsUnsupported
            }
            _ => continue,
        };
        return vec![settings_load_error(ReportedFailure::from(stopped))];
    }
    replace_effective_permission_rules(host, &detailed);

    let empty = PermissionRuleSet::default();
    let rules = match view {
        AllowlistView::Effective => host.permission_rules(),
        AllowlistView::Local => detailed.permission_sources.local.as_ref().unwrap_or(&empty),
        AllowlistView::User => detailed.permission_sources.user.as_ref().unwrap_or(&empty),
    };

    let mut body = String::new();
    if has_allowlist_rules(rules.rules()) {
        writeln!(body, "{} persistent allow rules:", view.label()).expect(WRITE_CANNOT_FAIL);
        write_allowlist_rule_groups(&mut body, rules.rules());
    } else {
        writeln!(body, "{} persistent allow rules: (none)", view.label()).expect(WRITE_CANNOT_FAIL);
    }

    if matches!(view, AllowlistView::Effective | AllowlistView::User)
        && let Some(shadow) = permission_shadow_label(&detailed.permission_sources, &PermissionScope::User)
    {
        writeln!(body, "user rules are shadowed by {shadow}").expect(WRITE_CANNOT_FAIL);
    }

    let malformed = rules.web_fetch_rules_that_can_never_match();
    if malformed > 0 {
        writeln!(
            body,
            "ignored {malformed} malformed web_fetch rule{}; expected domain:<canonical-hostname>",
            plural(malformed)
        )
        .expect(WRITE_CANNOT_FAIL);
    }

    vec![SemanticNotice::new(
        "allowlist",
        if malformed == 0 {
            NoticeTone::Neutral
        } else {
            NoticeTone::Warning
        },
        body.trim_end_matches('\n'),
    )]
}

/// The panel `/permissions` opens when it is asked what is confirmed.
///
/// Saved rules are left out: the `remember` and `revoke` subcommands that
/// would create them do not exist yet, so there is nothing of that kind to
/// list.
#[must_use]
pub fn permissions_panel(host: &dyn SessionCommandHost) -> InfoPanel {
    let snapshot = host.permissions_snapshot();
    InfoPanel::new(
        "Permissions",
        vec![
            InfoPanelRow::text("Mode", snapshot.mode_label()),
            InfoPanelRow::text("Change mode", PERMISSIONS_MODE_HINT),
            InfoPanelRow::bullets("Session grants", snapshot.session_grant_lines()),
        ],
    )
}

/// What `/permissions` says when it is asked what is confirmed.
fn permissions_status(host: &dyn SessionCommandHost) -> Vec<SemanticNotice> {
    let body = host.permissions_snapshot().render_interactive_body();
    vec![SemanticNotice::new(
        "permissions",
        NoticeTone::Neutral,
        format!("{body}\n{PERMISSIONS_USAGE}"),
    )]
}

/// Enforces what the settings now say from here on.
fn replace_effective_permission_rules(host: &mut dyn SessionCommandHost, detailed: &DetailedSettings) {
    host.replace_permission_rules(detailed.settings.permission_rules.clone().unwrap_or_default());
}

/// Reads the settings back, and calls a file it cannot resolve a failed read.
///
/// A read that leaves the runtime unable to say which file decides a setting has not told the caller
/// anything it can report.
async fn reread(host: &dyn SessionCommandHost) -> Result<DetailedSettings, ReportedFailure> {
    let detailed = host.read_settings().await?;
    match crate::settings_notice::post_commit_resolution_error(&detailed) {
        Some(failure) => Err(ReportedFailure::from(failure)),
        None => Ok(detailed),
    }
}

/// The half-sentence appended when the change landed but nothing can be read.
fn reload_failed(failure: ReportedFailure) -> String {
    format!("saved but effective source unknown and runtime reload failed ({failure})")
}

/// Turns `/fast` on or off for the model that is running.
async fn toggle_fast_for_model(host: &mut dyn SessionCommandHost, model: &SettingsModel) -> Vec<SemanticNotice> {
    if host.fast_mode() {
        return apply_fast_mode(host, false, Announcement::Announce, Persistence::Persist).await;
    }

    if !host.abilities(model).supports_fast_mode {
        return vec![SemanticNotice::new(
            "fast",
            NoticeTone::Neutral,
            "This model does not come with a fast mode.",
        )];
    }

    apply_fast_mode(host, true, Announcement::Announce, Persistence::Persist).await
}

/// Asks for faster inference from here on, or stops asking.
async fn apply_fast_mode(
    host: &mut dyn SessionCommandHost,
    enabled: bool,
    announce: Announcement,
    persist: Persistence,
) -> Vec<SemanticNotice> {
    let previous = host.fast_mode();
    host.set_fast_mode(enabled);
    trace_log!(
        host.tracer(),
        SESSION_SCOPE,
        "fast mode changed old={previous} new={enabled} model={} supports_fast={}",
        host.model().as_str(),
        host.abilities(host.model()).supports_fast_mode
    );

    let mut notices = Vec::new();
    if persist == Persistence::Persist {
        let patch = UserSettingsPatch {
            fast_mode: Some(enabled),
            ..UserSettingsPatch::default()
        };
        notices.extend(persist_preference_targets(host, patch, "fast", announce.commit()).await);
    }

    if announce == Announcement::Announce {
        notices.push(SemanticNotice::new("fast", NoticeTone::Neutral, on_or_off(enabled)));
        host.play_interaction_sound();
    }
    notices
}

/// Asks the model to think this hard from here on.
///
/// So the line it would have written is a line nothing can reach.
async fn apply_effort(
    host: &mut dyn SessionCommandHost,
    effort: ReasoningEffort,
    persist: Persistence,
) -> Vec<SemanticNotice> {
    host.set_effort(effort.clone());

    if persist == Persistence::ThisSessionOnly {
        return Vec::new();
    }
    let patch = UserSettingsPatch {
        effort: Some(effort),
        ..UserSettingsPatch::default()
    };
    persist_preference_targets(host, patch, "effort", CommitAnnouncement::Saved).await
}

/// Turns a typed query into the model it names.
async fn resolve_model_query(host: &dyn SessionCommandHost, query: &str) -> Option<SettingsModel> {
    if let Some(ids) = host.cached_model_ids().await
        && let Some(resolved) = resolve_model_query_from_ids(&ids, query)
    {
        return Some(resolved);
    }

    let Some(ids) = host.fetch_model_ids().await else {
        return SettingsModel::new(query).ok();
    };
    resolve_model_query_from_ids(&ids, query).or_else(|| SettingsModel::new(query).ok())
}

/// The model in `ids` a person typing `query` meant, where one of them is.
///
/// An exact name wins outright; otherwise the highest-scoring near miss does,
/// and a query that scores nothing anywhere names nothing here.
fn resolve_model_query_from_ids(ids: &[SettingsModel], query: &str) -> Option<SettingsModel> {
    if query.trim_matches([' ', '\t', '\r', '\n']).is_empty() {
        return None;
    }
    let query = Query::new(query);
    let mut best = None;
    for id in ids {
        let Some((tier, field)) = model_rank(&query, id.as_str()) else {
            continue;
        };
        let rank = (tier, std::cmp::Reverse(field));
        if best.is_none_or(|(old, _)| rank > old) {
            best = Some((rank, id));
        }
    }
    best.map(|(_, id)| id.clone())
}

/// Runs turns on `resolved` from here on, and writes it down.
async fn set_resolved_model(host: &mut dyn SessionCommandHost, resolved: &SettingsModel) -> Vec<SemanticNotice> {
    let mut notices = set_resolved_model_runtime(host, resolved);
    let patch = UserSettingsPatch {
        model_preference: Some(ModelPreferencePatch {
            provider: ProviderId::Gateway,
            model: resolved.clone(),
        }),
        ..UserSettingsPatch::default()
    };
    notices.extend(persist_preference_targets(host, patch, "model", CommitAnnouncement::OnlyWarnings).await);
    notices
}

/// Runs turns on `resolved` from here on, changing nothing on disk.
fn set_resolved_model_runtime(host: &mut dyn SessionCommandHost, resolved: &SettingsModel) -> Vec<SemanticNotice> {
    host.set_model(resolved);

    let prefix = if host.responding() {
        "Next turn will use "
    } else {
        "Switched to "
    };
    let line = format!("{prefix}{}", resolved.as_str());
    host.play_interaction_sound();
    vec![SemanticNotice::new("", NoticeTone::Neutral, line)]
}

/// Remembers typed prompts between sessions, or stops, and says so.
async fn history_preference(
    host: &mut dyn SessionCommandHost,
    enabled: bool,
    runtime: RuntimeChange,
) -> Vec<SemanticNotice> {
    let patch = UserSettingsPatch {
        prompt_history_enabled: Some(enabled),
        ..UserSettingsPatch::default()
    };
    let commit = host.save_preferences(patch.clone()).await;

    let outcome = match commit.settings {
        CommitAttempt::Failed(failure) => {
            if enabled {
                host.set_prompt_history(false);
            }
            return vec![user_settings_failure_notice("history", &failure, runtime)];
        }
        CommitAttempt::Answered(outcome) => outcome,
    };
    if enabled {
        host.set_prompt_history(true);
    }

    commit_report(
        &*host,
        "history",
        &patch,
        &outcome,
        commit.session_error,
        CommitAnnouncement::Saved,
    )
    .await
    .into_notice()
    .into_iter()
    .collect()
}

/// Writes preferences down, and says whatever that is worth saying.
async fn persist_preference_targets(
    host: &mut dyn SessionCommandHost,
    patch: UserSettingsPatch,
    label: &str,
    announce: CommitAnnouncement,
) -> Vec<SemanticNotice> {
    let commit = host.save_preferences(patch.clone()).await;
    let session_error = commit.session_error;
    let mut notices = Vec::new();

    let saved = match commit.settings {
        CommitAttempt::Failed(failure) => {
            let name = failure.error.name();
            trace_log!(
                host.tracer(),
                SESSION_SCOPE,
                "{label} settings persistence failed err={name}"
            );
            notices.push(user_settings_failure_notice(label, &failure, RuntimeChange::Applied));
            false
        }
        CommitAttempt::Answered(outcome) => {
            let report = commit_report(&*host, label, &patch, &outcome, session_error, announce).await;
            notices.extend(report.into_notice());
            true
        }
    };

    if let Some(error) = session_error {
        trace_log!(
            host.tracer(),
            SESSION_SCOPE,
            "{label} session persistence failed err={error}"
        );
        if !saved {
            notices.push(SemanticNotice::new(
                label,
                NoticeTone::Error,
                "failed to persist current session",
            ));
        }
    }
    notices
}

/// What telling a person their settings were saved comes to.
async fn commit_report(
    host: &dyn SessionCommandHost,
    label: &str,
    patch: &UserSettingsPatch,
    outcome: &CommitOutcome,
    session_error: Option<ReportedFailure>,
    announce: CommitAnnouncement,
) -> CommitReport {
    match host.read_settings().await {
        Ok(detailed) => user_settings_commit_notice(label, patch, outcome, session_error, announce, &detailed),
        Err(failure) => CommitReport::SourcesUnknown {
            notice: user_settings_commit_unknown_source_notice(label, outcome, session_error, failure),
            failure,
        },
    }
}

/// Whether a new session replays what the last one showed.
fn startup_scrollback(detailed: &DetailedSettings) -> bool {
    detailed.settings.startup_scrollback.unwrap_or(true)
}

/// How a switch is written back to the person who threw it.
const fn on_or_off(enabled: bool) -> &'static str {
    if enabled { "on" } else { "off" }
}

/// The `s` on the end of a count that is not one.
const fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn trim_blanks(text: &str) -> &str {
    text.trim_matches([' ', '\t'])
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod effort_tests;
