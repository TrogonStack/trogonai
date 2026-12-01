use futures_executor::block_on;
use trogonai_harness_config::{
    CommitFailure, CommittedSettings, ConfigDiagnostic, ConfigLayer, ConfigSource, ConfigSources, DurablePath,
    LegacyCleanup, PermissionSourceViews, Settings, SettingsScope, StoreError,
};
use trogonai_harness_permissions::RuleGate;
use trogonai_harness_types::EffortName;
use trogonai_harness_workspace::WorkspaceRoot;

use super::*;

struct Fake {
    model: SettingsModel,
    fast_mode: bool,
    effort: Option<ReasoningEffort>,
    prompt_history: Option<bool>,
    mode: PermissionMode,
    root: WorkspaceRoot,
    durable: DurablePath,
    gate: RuleGate,
    rules: PermissionRuleSet,
    abilities: ModelAbilities,
    responding: bool,
    tools: Vec<String>,
    tracer: Tracer,
    catalog: Option<Vec<SettingsModel>>,
    fetched: Option<Vec<SettingsModel>>,
    settings: Result<DetailedSettings, ReportedFailure>,
    mutations: Vec<PermissionMutation>,
    mutation_answer: Result<CommitOutcome, ReportedFailure>,
    saved: Vec<UserSettingsPatch>,
    save_answer: Option<PreferenceCommit>,
    sounds: usize,
    reset: usize,
}

fn model(name: &str) -> SettingsModel {
    SettingsModel::new(name).expect("the test names a usable model")
}

fn high() -> ReasoningEffort {
    ReasoningEffort::Named(EffortName::new("high").expect("high is a usable effort name"))
}

fn detailed() -> DetailedSettings {
    DetailedSettings {
        service_tier_override: None,
        settings: Settings::default(),
        diagnostics: Vec::new(),
        sources: ConfigSources::default(),
        permission_sources: PermissionSourceViews::default(),
        may_store_prompt_history: true,
        additional_directories: None,
        permission_rules_unreadable: false,
    }
}

fn committed() -> CommitOutcome {
    CommitOutcome::Committed(CommittedSettings {
        scope: SettingsScope::User,
        cleanup: LegacyCleanup::default(),
        permission_rules_removed: 2,
        authority_reduced: false,
    })
}

impl Fake {
    fn new() -> Self {
        Self {
            model: model("sonnet"),
            fast_mode: false,
            effort: None,
            prompt_history: None,
            mode: PermissionMode::Ask,
            root: WorkspaceRoot::new("/work").expect("the test names a usable root"),
            durable: DurablePath::new("/work").expect("the test names a usable root"),
            gate: RuleGate::new(PermissionRuleSet::default()),
            rules: PermissionRuleSet::default(),
            abilities: ModelAbilities::default(),
            responding: false,
            tools: vec!["bash".to_owned()],
            tracer: Tracer::disabled(),
            catalog: None,
            fetched: None,
            settings: Ok(detailed()),
            mutations: Vec::new(),
            mutation_answer: Ok(committed()),
            saved: Vec::new(),
            save_answer: None,
            sounds: 0,
            reset: 0,
        }
    }
}

#[async_trait]
impl SessionCommandHost for Fake {
    fn model(&self) -> &SettingsModel {
        &self.model
    }
    fn fast_mode(&self) -> bool {
        self.fast_mode
    }
    fn permission_mode(&self) -> PermissionMode {
        self.mode
    }
    fn workspace_root(&self) -> &DurablePath {
        &self.durable
    }
    fn agent_step_limit(&self) -> usize {
        40
    }
    fn permission_rules(&self) -> &PermissionRuleSet {
        &self.rules
    }
    fn permissions_snapshot(&self) -> PermissionsSnapshot<'_> {
        self.gate.snapshot(&self.root, self.mode)
    }
    fn abilities(&self, _model: &SettingsModel) -> ModelAbilities {
        self.abilities
    }
    fn responding(&self) -> bool {
        self.responding
    }
    fn is_registered_tool(&self, name: &str) -> bool {
        self.tools.iter().any(|tool| tool == name)
    }
    fn tracer(&self) -> &Tracer {
        &self.tracer
    }
    fn set_model(&mut self, model: &SettingsModel) {
        self.model = model.clone();
    }
    fn set_effort(&mut self, effort: ReasoningEffort) {
        self.effort = Some(effort);
    }
    fn set_fast_mode(&mut self, enabled: bool) {
        self.fast_mode = enabled;
    }
    fn set_prompt_history(&mut self, enabled: bool) {
        self.prompt_history = Some(enabled);
    }
    fn set_permission_mode(&mut self, mode: PermissionMode) {
        self.mode = mode;
    }
    fn reset_permissions(&mut self) {
        self.reset += 1;
        self.mode = PermissionMode::Ask;
    }
    fn replace_permission_rules(&mut self, rules: PermissionRuleSet) {
        self.rules = rules;
    }
    fn play_interaction_sound(&mut self) {
        self.sounds += 1;
    }
    async fn cached_model_ids(&self) -> Option<Vec<SettingsModel>> {
        self.catalog.clone()
    }
    async fn fetch_model_ids(&self) -> Option<Vec<SettingsModel>> {
        self.fetched.clone()
    }
    async fn read_settings(&self) -> Result<DetailedSettings, ReportedFailure> {
        self.settings.clone()
    }
    async fn change_permissions(&mut self, mutation: PermissionMutation) -> Result<CommitOutcome, ReportedFailure> {
        self.mutations.push(mutation);
        self.mutation_answer.clone()
    }
    async fn save_preferences(&mut self, patch: UserSettingsPatch) -> PreferenceCommit {
        self.saved.push(patch);
        self.save_answer.clone().unwrap_or(PreferenceCommit {
            settings: CommitAttempt::Answered(committed()),
            session_error: None,
        })
    }
}

fn bodies(notices: &[SemanticNotice]) -> Vec<&str> {
    notices.iter().map(|notice| notice.body.as_str()).collect()
}

fn one(notices: &[SemanticNotice]) -> &SemanticNotice {
    assert_eq!(notices.len(), 1, "{:?}", bodies(notices));
    &notices[0]
}

#[test]
fn model_with_no_query_says_which_model_is_running() {
    let mut host = Fake::new();
    let notices = block_on(handle_model(&mut host, ""));
    let notice = one(&notices);
    assert_eq!(notice.topic, "model");
    assert_eq!(notice.body, "sonnet");
    assert_eq!(host.saved.len(), 0);
}

#[test]
fn model_takes_an_exact_name_over_a_closer_looking_one() {
    let mut host = Fake::new();
    host.catalog = Some(vec![model("opus-latest"), model("opus")]);
    let notices = block_on(handle_model(&mut host, "opus"));
    assert_eq!(host.model.as_str(), "opus");
    assert!(bodies(&notices).contains(&"Switched to opus"));
}

#[test]
fn model_asks_the_provider_when_nothing_is_cached() {
    let mut host = Fake::new();
    host.fetched = Some(vec![model("haiku-4-5")]);
    block_on(handle_model(&mut host, "haiku"));
    assert_eq!(host.model.as_str(), "haiku-4-5");
}

#[test]
fn model_keeps_a_name_no_catalog_lists() {
    let mut host = Fake::new();
    let notices = block_on(handle_model(&mut host, "some-private-deployment"));
    assert_eq!(host.model.as_str(), "some-private-deployment");
    assert!(bodies(&notices).contains(&"Switched to some-private-deployment"));
}

#[test]
fn model_refuses_a_name_that_could_never_be_saved() {
    let mut host = Fake::new();
    let notices = block_on(handle_model(&mut host, " padded "));
    let notice = one(&notices);
    assert_eq!(notice.tone, NoticeTone::Error);
    assert_eq!(host.model.as_str(), "sonnet");
    assert!(host.saved.is_empty());
}

#[test]
fn model_says_the_switch_lands_next_turn_while_one_is_running() {
    let mut host = Fake::new();
    host.responding = true;
    let notices = block_on(handle_model(&mut host, "opus"));
    assert!(bodies(&notices).contains(&"Next turn will use opus"));
    assert_eq!(host.sounds, 1);
}

#[test]
fn permissions_modes_carry_the_tone_the_mode_deserves() {
    for (word, mode, tone) in [
        ("ask", PermissionMode::Ask, NoticeTone::Neutral),
        ("auto", PermissionMode::Auto, NoticeTone::Neutral),
        ("yolo", PermissionMode::Yolo, NoticeTone::Warning),
        ("full-access", PermissionMode::Yolo, NoticeTone::Warning),
    ] {
        let mut host = Fake::new();
        let notices = handle_permissions(&mut host, word);
        let notice = one(&notices);
        assert_eq!(notice.body, format!("mode set to {}", mode.label()));
        assert_eq!(notice.tone, tone);
        assert_eq!(host.mode, mode);
    }
}

#[test]
fn permissions_reset_clears_what_this_session_approved() {
    let mut host = Fake::new();
    host.mode = PermissionMode::Yolo;
    let notices = handle_permissions(&mut host, "reset");
    assert_eq!(one(&notices).body, "permissions reset to ask, session grants cleared");
    assert_eq!(host.reset, 1);
    assert_eq!(host.mode, PermissionMode::Ask);
}

#[test]
fn permissions_says_how_to_use_it_when_it_cannot_tell_what_was_asked() {
    let mut host = Fake::new();
    let notices = handle_permissions(&mut host, "sometimes");
    assert_eq!(one(&notices).tone, NoticeTone::Error);
    assert_eq!(one(&notices).topic, "");
    assert_eq!(one(&notices).body, PERMISSIONS_USAGE);
}

#[test]
fn permissions_with_nothing_asked_shows_what_is_in_force() {
    let mut host = Fake::new();
    let notices = handle_permissions(&mut host, "");
    assert_eq!(one(&notices).topic, "permissions");
    assert!(one(&notices).body.contains("mode=ask"));
    assert!(one(&notices).body.contains("configured rules: (none)"));
    assert!(one(&notices).body.contains("session grants: (none)"));
    assert!(one(&notices).body.ends_with(PERMISSIONS_USAGE));
}

#[test]
fn the_permissions_panel_shows_mode_the_way_to_change_it_and_grants() {
    let host = Fake::new();
    let panel = permissions_panel(&host);
    assert_eq!(panel.title(), "Permissions");
    let labels: Vec<_> = panel.rows().iter().map(InfoPanelRow::label).collect();
    assert_eq!(labels, ["Mode", "Change mode", "Session grants"]);
    assert_eq!(panel.rows()[0].lines(), ["ask"]);
    assert_eq!(panel.rows()[1].lines(), ["/permissions ask, auto, yolo, or reset"]);
    assert_eq!(panel.rows()[2].lines(), ["none"]);
}

#[test]
fn the_status_panel_leads_with_the_session_and_whether_it_is_saved() {
    let id = SessionId::new("s-42").unwrap();
    let status = StatusSnapshot::new("sonnet", PermissionMode::Ask, "/work");
    let session_of = |record| status_panel(record, &status).rows()[0].lines()[0].clone();
    assert_eq!(session_of(SessionRecord::Saved(&id)), "s-42 (saved)");
    assert_eq!(session_of(SessionRecord::NotSavedYet(&id)), "s-42 (not saved yet)");
    assert_eq!(session_of(SessionRecord::Unavailable), "none");
    let panel = status_panel(SessionRecord::Saved(&id), &status);
    assert_eq!(panel.title(), "Status");
    assert_eq!(panel.rows()[0].label(), "Session");
    assert!(
        panel
            .rows()
            .iter()
            .any(|row| row.label() == "Permission mode" && row.lines() == ["ask"])
    );
}

#[test]
fn allowlist_add_stores_the_rule_it_was_given() {
    let mut host = Fake::new();
    let notices = block_on(handle_allowlist(&mut host, "add command git status"));
    assert_eq!(host.mutations.len(), 1);
    assert!(matches!(
        host.mutations[0].scope,
        PermissionScope::Local(ref path) if path.as_str() == "/work"
    ));
    assert!(matches!(
        host.mutations[0].patch,
        PermissionPatch::Add(ref rule) if rule.action == PermissionAction::Allow
    ));
    assert_eq!(one(&notices).tone, NoticeTone::Neutral);
    assert!(one(&notices).body.starts_with("added "));
}

#[test]
fn allowlist_writes_to_the_scope_that_was_named() {
    let mut host = Fake::new();
    block_on(handle_allowlist(&mut host, "user add command git status"));
    assert!(matches!(host.mutations[0].scope, PermissionScope::User));
}

#[test]
fn allowlist_remove_says_so_when_there_was_no_such_rule() {
    let mut host = Fake::new();
    host.mutation_answer = Ok(CommitOutcome::Unchanged);
    let notices = block_on(handle_allowlist(&mut host, "remove command git status"));
    assert!(one(&notices).body.starts_with("no matching rule for "));
    assert_eq!(one(&notices).tone, NoticeTone::Neutral);
}

#[test]
fn allowlist_reset_counts_what_it_dropped() {
    let mut host = Fake::new();
    let notices = block_on(handle_allowlist(&mut host, "reset commands"));
    assert_eq!(one(&notices).body, "reset commands: removed 2 rules (scope=local)");
}

#[test]
fn allowlist_reset_says_rule_singular_for_one_rule() {
    let mut host = Fake::new();
    host.mutation_answer = Ok(CommitOutcome::Committed(CommittedSettings {
        scope: SettingsScope::User,
        cleanup: LegacyCleanup::default(),
        permission_rules_removed: 1,
        authority_reduced: false,
    }));
    let notices = block_on(handle_allowlist(&mut host, "user reset all"));
    assert_eq!(one(&notices).body, "reset all: removed 1 rule (scope=user)");
}

#[test]
fn allowlist_warns_when_the_change_landed_but_nothing_can_be_read_back() {
    let mut host = Fake::new();
    host.settings = Err(ReportedFailure::from(ResolutionFailure::InvalidSettingsFormat));
    let notices = block_on(handle_allowlist(&mut host, "add command git status"));
    assert_eq!(one(&notices).tone, NoticeTone::Warning);
    assert!(one(&notices).body.contains("runtime reload failed"));
}

#[test]
fn allowlist_reports_a_refused_write_under_the_scope_it_tried() {
    let mut host = Fake::new();
    host.mutation_answer = Err(ReportedFailure::from(ResolutionFailure::DurablePathUnsafe));
    let notices = block_on(handle_allowlist(&mut host, "user add command git status"));
    assert_eq!(one(&notices).tone, NoticeTone::Error);
    assert_eq!(
        one(&notices).body,
        "failed to add rule to settings (scope=user, error=DurablePathUnsafe)"
    );
}

#[test]
fn allowlist_says_how_to_use_it_when_it_cannot_tell_what_was_asked() {
    for rest in [
        "sideways",
        "add",
        "add nonsense pattern",
        "reset sideways",
        "view sideways",
        "user",
    ] {
        let mut host = Fake::new();
        let notices = block_on(handle_allowlist(&mut host, rest));
        assert_eq!(one(&notices).tone, NoticeTone::Error, "{rest}");
        assert_eq!(one(&notices).topic, "", "{rest}");
        assert!(one(&notices).body.starts_with("usage: /allowlist"), "{rest}");
        assert!(host.mutations.is_empty(), "{rest}");
    }
}

#[test]
fn allowlist_with_nothing_asked_shows_the_rules_in_force() {
    let mut host = Fake::new();
    let notices = block_on(handle_allowlist(&mut host, ""));
    assert_eq!(one(&notices).topic, "allowlist");
    assert_eq!(one(&notices).body, "effective persistent allow rules: (none)");
}

#[test]
fn allowlist_shows_the_scope_it_was_asked_for() {
    let mut host = Fake::new();
    let notices = block_on(handle_allowlist(&mut host, "view user"));
    assert_eq!(one(&notices).body, "user persistent allow rules: (none)");
}

#[test]
fn allowlist_warns_about_web_fetch_rules_that_can_never_match() {
    let mut host = Fake::new();
    host.rules = PermissionRuleSet::new(vec![PermissionRule::new(
        "web_fetch",
        "https://example.com",
        PermissionAction::Allow,
    )]);
    let mut settings = detailed();
    settings.settings.permission_rules = Some(host.rules.clone());
    host.settings = Ok(settings);
    let notices = block_on(handle_allowlist(&mut host, ""));
    assert_eq!(one(&notices).tone, NoticeTone::Warning);
    assert!(one(&notices).body.contains("ignored 1 malformed web_fetch rule;"));
}

#[test]
fn allowlist_refuses_to_show_rules_it_could_not_finish_reading() {
    let mut host = Fake::new();
    let mut settings = detailed();
    settings.diagnostics = vec![ConfigDiagnostic::new(
        ConfigLayer::User,
        ConfigDiagnosticCause::DurablePathUnsafe,
    )];
    host.settings = Ok(settings);
    let notices = block_on(handle_allowlist(&mut host, ""));
    assert_eq!(one(&notices).topic, "settings");
    assert_eq!(one(&notices).body, "Failed to load settings: DurablePathUnsafe");
}

#[test]
fn settings_with_nothing_asked_reports_what_is_in_force() {
    let mut host = Fake::new();
    let notices = block_on(handle_settings(&mut host, "  "));
    let body = &one(&notices).body;
    assert!(body.starts_with("model: sonnet\n"), "{body}");
    assert!(body.contains("\npermission_mode: ask\n"), "{body}");
    assert!(body.contains("\nworkspace: /work\n"), "{body}");
    assert!(body.contains("\nstep_limit: 40\n"), "{body}");
    assert!(body.ends_with("\nstartup_scrollback: on"), "{body}");
}

#[test]
fn settings_toggles_startup_scrollback_off_when_no_value_is_given() {
    let mut host = Fake::new();
    block_on(handle_settings(&mut host, "startup-scrollback"));
    assert_eq!(
        host.saved[0].startup_scrollback,
        Some(false),
        "on by default, so toggling turns it off"
    );
}

#[test]
fn settings_takes_the_value_it_was_handed() {
    let mut host = Fake::new();
    let notices = block_on(handle_settings(&mut host, "startup-scrollback on"));
    assert_eq!(host.saved[0].startup_scrollback, Some(true));
    let body = &notices.last().expect("a notice is written").body;
    assert!(body.starts_with("startup_scrollback: on "), "{body}");
}

#[test]
fn settings_says_when_a_saved_default_only_takes_effect_next_launch() {
    let mut host = Fake::new();
    let mut settings = detailed();
    settings
        .sources
        .state(SourcedSetting::StartupScrollback, ConfigSource::UserGlobal);
    host.settings = Ok(settings);
    let notices = block_on(handle_settings(&mut host, "startup-scrollback off"));
    let body = &notices.last().expect("a notice is written").body;
    assert_eq!(body, "startup_scrollback: off (applies on next launch)");
}

#[test]
fn settings_names_the_file_still_deciding_a_saved_default() {
    let mut host = Fake::new();
    let mut settings = detailed();
    settings
        .sources
        .state(SourcedSetting::StartupScrollback, ConfigSource::UserWorkspace);
    host.settings = Ok(settings);
    let notices = block_on(handle_settings(&mut host, "startup-scrollback off"));
    let body = &notices.last().expect("a notice is written").body;
    assert!(body.contains("current source="), "{body}");
}

#[test]
fn settings_says_how_to_use_it_when_it_cannot_tell_what_was_asked() {
    for rest in ["scrollback", "startup-scrollback maybe", "startup-scrollback on off"] {
        let mut host = Fake::new();
        let notices = block_on(handle_settings(&mut host, rest));
        assert_eq!(one(&notices).tone, NoticeTone::Error, "{rest}");
        assert_eq!(one(&notices).topic, "", "{rest}");
        assert_eq!(one(&notices).body, "usage: /settings [startup-scrollback [on|off]]");
        assert!(host.saved.is_empty(), "{rest}");
    }
}

#[test]
fn settings_reports_a_read_it_could_not_finish() {
    let mut host = Fake::new();
    host.settings = Err(ReportedFailure::from(ResolutionFailure::SettingsPrimaryTooLarge));
    let notices = block_on(handle_settings(&mut host, ""));
    assert_eq!(one(&notices).body, "Failed to load settings: SettingsPrimaryTooLarge");
}

#[test]
fn history_off_stops_remembering_before_it_writes_the_choice_down() {
    let mut host = Fake::new();
    block_on(handle_history(&mut host, "off"));
    assert_eq!(host.prompt_history, Some(false));
    assert_eq!(host.saved[0].prompt_history_enabled, Some(false));
}

#[test]
fn history_on_starts_remembering_only_once_the_choice_is_written_down() {
    let mut host = Fake::new();
    host.save_answer = Some(PreferenceCommit {
        settings: CommitAttempt::Failed(CommitFailure {
            error: StoreError::InvalidFormat,
            cleanup: LegacyCleanup::default(),
        }),
        session_error: None,
    });
    let notices = block_on(handle_history(&mut host, "on"));
    assert_eq!(
        host.prompt_history,
        Some(false),
        "a choice that could not be saved is not one this session acts on"
    );
    assert_eq!(one(&notices).topic, "history");
    assert_eq!(one(&notices).tone, NoticeTone::Error);
}

#[test]
fn history_says_what_it_offers_when_it_cannot_tell_what_was_asked() {
    let mut host = Fake::new();
    let notices = block_on(handle_history(&mut host, "sometimes"));
    assert_eq!(one(&notices).body, "prompt history options: on, off");
    assert_eq!(one(&notices).tone, NoticeTone::Error);
    assert!(host.saved.is_empty());
}

#[test]
fn fast_says_so_when_the_model_does_not_come_with_one() {
    let mut host = Fake::new();
    let notices = block_on(toggle_fast(&mut host));
    assert_eq!(one(&notices).body, "This model does not come with a fast mode.");
    assert!(!host.fast_mode);
    assert!(host.saved.is_empty());
}

#[test]
fn fast_turns_on_for_a_model_that_offers_it() {
    let mut host = Fake::new();
    host.abilities.supports_fast_mode = true;
    let notices = block_on(toggle_fast(&mut host));
    assert!(host.fast_mode);
    assert_eq!(host.saved[0].fast_mode, Some(true));
    assert!(bodies(&notices).contains(&"on"));
    assert_eq!(host.sounds, 1);
}

#[test]
fn fast_turns_off_even_for_a_model_that_does_not_offer_it() {
    let mut host = Fake::new();
    host.fast_mode = true;
    let notices = block_on(toggle_fast(&mut host));
    assert!(!host.fast_mode);
    assert!(bodies(&notices).contains(&"off"));
}

#[test]
fn effort_from_settings_changes_this_session_and_the_next_one() {
    let mut host = Fake::new();
    block_on(select_effort_from_settings(&mut host, high()));
    assert_eq!(host.effort, Some(high()));
    assert_eq!(host.saved[0].effort, Some(high()));
}

#[test]
fn the_picker_writes_one_settings_entry_for_the_whole_choice() {
    let mut host = Fake::new();
    host.abilities = ModelAbilities {
        offers_effort_levels: true,
        supports_fast_mode: true,
    };
    let notices = block_on(select_model_from_picker(&mut host, &model("opus"), high(), true));
    assert_eq!(host.saved.len(), 1, "one choice is one entry");
    let patch = &host.saved[0];
    assert_eq!(
        patch
            .model_preference
            .as_ref()
            .map(|preference| preference.model.as_str()),
        Some("opus")
    );
    assert_eq!(patch.effort, Some(high()));
    assert_eq!(patch.fast_mode, Some(true));
    assert!(bodies(&notices).contains(&"Switched to opus"));
}

#[test]
fn the_picker_leaves_out_what_the_model_does_not_offer() {
    let mut host = Fake::new();
    let notices = block_on(select_model_from_picker(&mut host, &model("opus"), high(), true));
    let patch = &host.saved[0];
    assert_eq!(patch.effort, None);
    assert_eq!(patch.fast_mode, None);
    assert_eq!(host.effort, None);
    assert!(!host.fast_mode);
    assert!(bodies(&notices).contains(&"Switched to opus"));
}

#[test]
fn a_session_record_that_failed_is_reported_only_when_the_file_took_it() {
    let mut host = Fake::new();
    host.save_answer = Some(PreferenceCommit {
        settings: CommitAttempt::Failed(CommitFailure {
            error: StoreError::InvalidFormat,
            cleanup: LegacyCleanup::default(),
        }),
        session_error: Some(ReportedFailure::named("Whatever")),
    });
    let notices = block_on(handle_model(&mut host, "opus"));
    let bodies = bodies(&notices);
    assert!(bodies.contains(&"failed to persist current session"), "{bodies:?}");
}

#[test]
fn status_reaches_a_session_under_its_own_topic() {
    let snapshot = StatusSnapshot::new("sonnet", PermissionMode::Ask, "/work");
    let notice = show_status(&snapshot);
    assert_eq!(notice.topic, "status");
    assert_eq!(notice.tone, NoticeTone::Neutral);
    assert!(notice.body.contains("sonnet"));
}
