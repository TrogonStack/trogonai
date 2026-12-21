use futures_executor::block_on;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use trogonai_harness_config::settings_patch::OpenMode;
use trogonai_harness_config::settings_store::StoreHost;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_output::ModelOrigin;

#[test]
fn a_run_with_nothing_configured_takes_every_default() {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new().with_directory("/work"));
    let environment = MapEnvironment::new();
    let paths = ConfigPaths::without_home("/work").expect("a workspace root");

    let state = block_on(load_startup_state_without_credentials(
        &paths,
        None,
        files,
        &environment,
        "gpt-5",
        trogonai_harness_config::steps::MaxAgentSteps::from_count(40),
    ))
    .expect("a run with no settings still starts");

    assert_eq!(state.selected_model, "gpt-5");
    assert_eq!(state.configured_model, "gpt-5");
    assert_eq!(state.model_source, ConfigSource::CompiledDefault);
    assert_eq!(state.permission_mode, PermissionMode::default());
    assert_eq!(
        state.agent_step_limit,
        trogonai_harness_config::steps::MaxAgentSteps::from_count(40)
    );
    assert!(state.credential.is_none());
    assert_eq!(state.stored_key_status, StoredKeyReadStatus::NotAttempted);
    assert!(state.workspace_access.directories().is_empty());
    assert!(state.notes_review);
}

#[test]
fn the_notes_review_is_on_unless_a_setting_turns_it_off() {
    let environment = MapEnvironment::new();
    let steps = trogonai_harness_config::steps::MaxAgentSteps::from_count(40);
    let unset = Settings::default();
    let off = Settings {
        notes_review: Some(false),
        ..Settings::default()
    };

    assert!(resolve_preferences(&unset, &environment, steps).notes_review);
    assert!(!resolve_preferences(&off, &environment, steps).notes_review);
}

#[test]
fn profile_stated_skill_link_directories_reach_the_run_resolved_and_ahead_of_the_environment() {
    let profile_dir = MemoryPrivateDir::new();
    profile_dir.put_file(
        "settings.json",
        br#"{"skill_symlink_authorities":["/opt/skills"]}"#.to_vec(),
        Mode::PRIVATE_FILE,
    );
    let clock = FixedClock::new();
    let profile = block_on(Store::open(
        profile_dir,
        "/home/ada/.trogonai-agent",
        OpenMode::ReadOnly,
        StoreHost::new(
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            Arc::new(FixedEntropy::zeroed()),
        ),
    ))
    .expect("a profile trogonai can read");
    let files: Arc<dyn FileSystem> = Arc::new(
        MemoryFileSystem::new()
            .with_directory("/work")
            .with_directory("/Volumes/store/skills")
            .with_link("/opt/skills", "/Volumes/store/skills"),
    );
    let environment = MapEnvironment::new().with(trogonai_harness_skills::SYMLINK_AUTHORITIES_VAR, "/nix/store");
    let paths = ConfigPaths::in_home("/home/ada", "/work").expect("a workspace root");

    let state = block_on(load_startup_state_without_credentials(
        &paths,
        Some(&profile),
        files,
        &environment,
        "gpt-5",
        trogonai_harness_config::steps::MaxAgentSteps::from_count(40),
    ))
    .expect("a run with a stated list starts");

    assert_eq!(
        state.skill_symlink_authorities.directories(),
        [
            std::path::PathBuf::from("/Volumes/store/skills"),
            std::path::PathBuf::from("/nix/store"),
        ]
    );
}

#[test]
fn an_embedded_run_resolves_a_symlinked_workspace_root_before_settling() {
    let files: Arc<dyn FileSystem> = Arc::new(
        MemoryFileSystem::new()
            .with_directory("/real/work")
            .with_link("/linked-work", "/real/work"),
    );
    let environment = MapEnvironment::new();

    let state = block_on(load_embedded_startup_state(
        files,
        std::path::Path::new("/home/ada"),
        std::path::Path::new("/linked-work"),
        &environment,
        "gpt-5",
        trogonai_harness_config::steps::MaxAgentSteps::Unbounded,
        &RunRoute::saved(),
    ))
    .expect("an embedded run still starts");

    assert_eq!(state.workspace_root.as_path(), std::path::Path::new("/real/work"));
}

/// The state an embedded run starts in over a workspace whose own
/// settings file holds `project`, beside a person's file holding `user`.
///
/// The embedded loader is what a child session's own runtime starts
/// through where one is hosted inside another surface, so what it reads
/// here is what such a child is capped by.
fn embedded_state_with_settings(project: Option<&str>, user: Option<&str>) -> StartupState {
    let paths = ConfigPaths::in_home("/home/ada", "/work").expect("a workspace root");
    let mut memory = MemoryFileSystem::new().with_directory("/work");
    if let Some(project) = project {
        let path = paths.workspace_settings();
        memory = memory.with_file(path.to_str().expect("a utf-8 path"), project);
    }
    if let Some(user) = user {
        let path = paths.user_settings().expect("a home has a profile");
        memory = memory.with_file(path.to_str().expect("a utf-8 path"), user);
    }
    let files: Arc<dyn FileSystem> = Arc::new(memory);
    block_on(load_embedded_startup_state(
        files,
        std::path::Path::new("/home/ada"),
        std::path::Path::new("/work"),
        &MapEnvironment::new(),
        "gpt-5",
        trogonai_harness_config::steps::MaxAgentSteps::Unbounded,
        &RunRoute::saved(),
    ))
    .expect("an embedded run starts")
}

#[test]
fn an_embedded_run_starts_with_the_child_step_cap_its_settings_state() {
    let state = embedded_state_with_settings(Some(r#"{"max_agent_steps": 40, "max_subagent_steps": 6}"#), None);

    assert_eq!(
        state.agent_step_limit,
        trogonai_harness_config::steps::MaxAgentSteps::from_count(40)
    );
    assert_eq!(
        state.subagent_step_limit,
        trogonai_harness_config::steps::MaxAgentSteps::from_count(6)
    );
}

#[test]
fn an_embedded_run_whose_settings_cap_no_child_gives_children_the_default_cap() {
    let state = embedded_state_with_settings(Some(r#"{"max_agent_steps": 40}"#), None);

    assert_eq!(
        state.subagent_step_limit,
        trogonai_harness_config::steps::MaxAgentSteps::from_count(100)
    );
}

#[test]
fn a_child_step_cap_of_zero_leaves_children_uncapped() {
    let state = embedded_state_with_settings(Some(r#"{"max_subagent_steps": 0}"#), None);

    assert_eq!(
        state.subagent_step_limit,
        trogonai_harness_config::steps::MaxAgentSteps::Unbounded
    );
}

#[test]
fn an_embedded_run_does_not_take_a_child_step_cap_from_the_persons_own_file() {
    // An embedded run reads the workspace's settings and nothing else, so
    // a cap a person keeps in their profile does not reach a child whose
    // runtime starts this way. It has to be stated for the workspace.
    let state = embedded_state_with_settings(None, Some(r#"{"max_subagent_steps": 6}"#));

    assert_eq!(
        state.subagent_step_limit,
        trogonai_harness_config::DEFAULT_SUBAGENT_STEPS
    );
}

#[test]
fn a_run_that_reads_the_persons_profile_takes_their_child_step_cap_from_it() {
    let profile_dir = MemoryPrivateDir::new();
    profile_dir.put_file(
        "settings.json",
        br#"{"max_subagent_steps": 6}"#.to_vec(),
        Mode::PRIVATE_FILE,
    );
    let clock = FixedClock::new();
    let profile = block_on(Store::open(
        profile_dir,
        "/home/ada/.trogonai-agent",
        OpenMode::ReadOnly,
        StoreHost::new(
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            Arc::new(FixedEntropy::zeroed()),
        ),
    ))
    .expect("a profile trogonai can read");
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new().with_directory("/work"));
    let paths = ConfigPaths::in_home("/home/ada", "/work").expect("a workspace root");

    // A loader handed the profile, as the interactive shell's and `ask`'s
    // are, unlike the embedded one above. Every one of them settles the
    // state through the same function.
    let state = block_on(load_startup_state_without_credentials(
        &paths,
        Some(&profile),
        files,
        &MapEnvironment::new(),
        "gpt-5",
        trogonai_harness_config::steps::MaxAgentSteps::Unbounded,
    ))
    .expect("a run with a profile starts");

    assert_eq!(
        state.subagent_step_limit,
        trogonai_harness_config::steps::MaxAgentSteps::from_count(6)
    );
}

#[test]
fn a_child_step_cap_stated_for_one_run_replaces_the_one_it_started_with() {
    let mut state = embedded_state_with_settings(Some(r#"{"max_subagent_steps": 6}"#), None);
    let mut for_this_run = trogonai_harness_config::Settings::new();
    for_this_run.max_subagent_steps = Some(trogonai_harness_config::steps::MaxAgentSteps::from_count(2));

    apply_run_settings(&mut state, &for_this_run, &MapEnvironment::new());

    assert_eq!(
        state.subagent_step_limit,
        trogonai_harness_config::steps::MaxAgentSteps::from_count(2)
    );
}

#[test]
fn the_permission_mode_environment_override_wins_over_settings() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_PERMISSION_MODE", "yolo");
    assert_eq!(
        load_permission_mode(&environment, Some(PermissionMode::Ask)),
        PermissionMode::Yolo
    );
}

#[test]
fn an_unparseable_permission_mode_override_falls_back_to_settings() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_PERMISSION_MODE", "not-a-mode");
    assert_eq!(
        load_permission_mode(&environment, Some(PermissionMode::Ask)),
        PermissionMode::Ask
    );
}

#[test]
fn no_configured_permission_mode_falls_back_to_the_default() {
    let environment = MapEnvironment::new();
    assert_eq!(load_permission_mode(&environment, None), PermissionMode::default());
}

#[test]
fn the_step_limit_environment_override_wins_over_settings() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_MAX_AGENT_STEPS", "7");
    assert_eq!(
        load_agent_step_limit(
            &environment,
            trogonai_harness_config::steps::MaxAgentSteps::Unbounded,
            Some(trogonai_harness_config::steps::MaxAgentSteps::from_count(3)),
        ),
        trogonai_harness_config::steps::MaxAgentSteps::from_count(7)
    );
}

#[test]
fn a_blank_model_override_is_ignored_in_favor_of_settings() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_MODEL", "   ");
    assert_eq!(
        initial_model_id(&environment, "default-model", Some("configured-model")),
        "configured-model"
    );
    assert!(!has_process_model_override(&environment));
}

#[test]
fn a_trimmed_model_override_wins_over_settings() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_MODEL", "  claude  ");
    assert_eq!(
        initial_model_id(&environment, "default-model", Some("configured-model")),
        "claude"
    );
    assert!(has_process_model_override(&environment));
}

#[test]
fn no_configured_model_falls_back_to_the_default() {
    let environment = MapEnvironment::new();
    assert_eq!(initial_model_id(&environment, "default-model", None), "default-model");
}

#[test]
fn sound_off_is_recognized_by_zero_word_and_case() {
    for spelling in ["0", "false", "FALSE", "off", "OFF"] {
        let environment = MapEnvironment::new().with("TROGONAI_AGENT_SOUND", spelling);
        assert_eq!(sound_env_override(&environment), Some(SoundLevel::Off));
    }
}

#[test]
fn sound_max_is_recognized_case_insensitively() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_SOUND", "MAX");
    assert_eq!(sound_env_override(&environment), Some(SoundLevel::Max));
}

#[test]
fn any_other_sound_value_turns_sound_on() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_SOUND", "1");
    assert_eq!(sound_env_override(&environment), Some(SoundLevel::On));
}

#[test]
fn no_sound_override_is_none() {
    let environment = MapEnvironment::new();
    assert_eq!(sound_env_override(&environment), None);
}

#[test]
fn startup_provider_chooses_only_its_provider_scoped_model() {
    let mut settings = Settings::new();
    settings.provider = Some(ProviderId::Gateway);
    settings
        .models
        .set(
            ProviderId::Gateway,
            trogonai_harness_config::settings_patch::SettingsModel::new("gateway/model").expect("valid model"),
        )
        .expect("gateway fits");
    settings
        .models
        .set(
            ProviderId::Codex,
            trogonai_harness_config::settings_patch::SettingsModel::new("gpt-model").expect("valid model"),
        )
        .expect("codex fits");
    let gateway = configured_provider_selection("default/model", &settings, None, None).expect("gateway model");
    assert_eq!(gateway.provider, ProviderId::Gateway);
    assert_eq!(gateway.model.as_str(), "gateway/model");

    settings.provider = Some(ProviderId::Codex);
    let codex = configured_provider_selection("default/model", &settings, None, None).expect("codex model");
    assert_eq!(codex.model.as_str(), "gpt-model");

    settings.provider = Some(ProviderId::Codex);
    settings.models = Default::default();
    assert_eq!(
        configured_provider_selection("default/model", &settings, None, None),
        Err(ProviderSelectionError::CodexModelNotSelected)
    );
}

#[test]
fn a_provider_with_nothing_saved_accepts_the_run_model() {
    let run = trogonai_harness_types::ModelId::new("run/model").expect("valid model");
    let mut settings = Settings::new();

    for (provider, missing) in [
        (ProviderId::Codex, ProviderSelectionError::CodexModelNotSelected),
        (ProviderId::Grok, ProviderSelectionError::GrokModelNotSelected),
        (
            ProviderId::parse("local").expect("a configured connection"),
            ProviderSelectionError::ConfiguredModelNotSelected(
                ProviderId::parse("local").expect("a configured connection"),
            ),
        ),
    ] {
        settings.provider = Some(provider);
        assert_eq!(
            configured_provider_selection("default/model", &settings, None, None),
            Err(missing)
        );
        let selected = configured_provider_selection("default/model", &settings, None, Some(&run))
            .expect("the run model stands in");
        assert_eq!(selected.provider, provider);
        assert_eq!(selected.model, run);
    }

    settings.provider = Some(ProviderId::Codex);
    settings
        .models
        .set(
            ProviderId::Codex,
            trogonai_harness_config::settings_patch::SettingsModel::new("gpt-saved").expect("valid model"),
        )
        .expect("codex fits");
    let saved = configured_provider_selection("default/model", &settings, None, Some(&run)).expect("saved model");
    assert_eq!(
        saved.model.as_str(),
        "gpt-saved",
        "a saved preference stays the preference"
    );

    settings.provider = Some(ProviderId::Gateway);
    let gateway = configured_provider_selection("default/model", &settings, None, Some(&run)).expect("gateway model");
    assert_eq!(gateway.model.as_str(), "default/model");
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the guidance a person reads when no model is selected is the contract under test"
    )
)]
fn a_missing_model_tells_the_user_both_ways_to_recover() {
    for (error, names) in [
        (
            ProviderSelectionError::CodexModelNotSelected,
            "`trogonai-agent provider codex`",
        ),
        (
            ProviderSelectionError::GrokModelNotSelected,
            "`trogonai-agent provider grok`",
        ),
        (
            ProviderSelectionError::ConfiguredModelNotSelected(
                ProviderId::parse("local").expect("a configured connection"),
            ),
            "`trogonai-agent provider local <model>`",
        ),
    ] {
        let message = error.to_string();
        assert!(message.contains(names), "{message}");
        assert!(message.contains("--model or TROGONAI_AGENT_MODEL"), "{message}");
    }
}

#[test]
fn a_blank_or_invalid_model_environment_is_no_run_model() {
    assert_eq!(model_env_override(&MapEnvironment::new()), None);
    assert_eq!(
        model_env_override(&MapEnvironment::new().with("TROGONAI_AGENT_MODEL", " \t ")),
        None
    );
    assert_eq!(
        model_env_override(&MapEnvironment::new().with("TROGONAI_AGENT_MODEL", "  gpt-env  "))
            .map(|model| model.as_str().to_owned()),
        Some("gpt-env".to_owned())
    );
}

fn status_for(environment: &MapEnvironment) -> Result<StartupStatus, StartupStateError> {
    status_with(None, environment)
}

fn status_with(profile: Option<&Store>, environment: &MapEnvironment) -> Result<StartupStatus, StartupStateError> {
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let sessions = trogonai_harness_auth::SessionStore::new(
        PrivateStore::new(MemoryPrivateDir::new() as Arc<dyn PrivateDirHandle>),
        Arc::new(clock.clone()) as Arc<dyn trogonai_harness_host::Clock>,
        Arc::new(trogonai_harness_host::memory::FixedTimer::on(clock.clone())) as Arc<dyn trogonai_harness_host::Timer>,
    );
    let resolver = CredentialResolver::new(
        &sessions,
        &trogonai_harness_host::NoSecretStore,
        &trogonai_harness_auth::NoOAuthTransport,
        environment,
        &clock,
    );
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new().with_directory("/work"));
    let paths = ConfigPaths::without_home("/work").expect("a workspace root");
    block_on(load_startup_status(
        &paths,
        profile,
        files,
        environment,
        "default/model",
        trogonai_harness_config::steps::MaxAgentSteps::from_count(40),
        &resolver,
    ))
}

#[test]
fn status_for_a_provider_with_nothing_saved_runs_on_the_model_environment() {
    let refused = status_for(&MapEnvironment::new().with("TROGONAI_AGENT_PROVIDER", "codex"));
    assert!(
        matches!(
            refused,
            Err(StartupStateError::ProviderSelection(
                ProviderSelectionError::CodexModelNotSelected
            ))
        ),
        "{refused:?}"
    );

    let blank = status_for(
        &MapEnvironment::new()
            .with("TROGONAI_AGENT_PROVIDER", "codex")
            .with("TROGONAI_AGENT_MODEL", "   "),
    );
    assert!(
        matches!(
            blank,
            Err(StartupStateError::ProviderSelection(
                ProviderSelectionError::CodexModelNotSelected
            ))
        ),
        "a blank TROGONAI_AGENT_MODEL is no run model: {blank:?}"
    );

    let status = status_for(
        &MapEnvironment::new()
            .with("TROGONAI_AGENT_PROVIDER", "codex")
            .with("TROGONAI_AGENT_MODEL", " gpt-env "),
    )
    .expect("TROGONAI_AGENT_MODEL stands in for the missing Codex model");
    assert_eq!(status.selected_model, "gpt-env");
}

#[test]
fn a_launch_on_a_provider_with_nothing_saved_takes_the_model_environment_without_saving_it() {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new().with_directory("/work"));
    let environment = MapEnvironment::new()
        .with("TROGONAI_AGENT_PROVIDER", "codex")
        .with("TROGONAI_AGENT_MODEL", "gpt-env");
    let paths = ConfigPaths::without_home("/work").expect("a workspace root");

    let state = block_on(load_startup_state_without_credentials(
        &paths,
        None,
        Arc::clone(&files),
        &environment,
        "default/model",
        trogonai_harness_config::steps::MaxAgentSteps::from_count(40),
    ))
    .expect("the run starts");

    assert_eq!(state.active_provider, ProviderId::Codex);
    assert_eq!(state.selected_model, "gpt-env");
    assert_eq!(state.model_source, ConfigSource::ProcessOverride);
    assert!(
        block_on(files.metadata(std::path::Path::new("/work/.trogonai-agent/settings.json"))).is_err(),
        "the run model is not written back"
    );
}

fn profile_holding(settings: &str) -> Store {
    let profile_dir = MemoryPrivateDir::new();
    profile_dir.put_file("settings.json", settings.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    let clock = FixedClock::new();
    block_on(Store::open(
        profile_dir,
        "/home/ada/.trogonai-agent",
        OpenMode::ReadOnly,
        StoreHost::new(
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            Arc::new(FixedEntropy::zeroed()),
        ),
    ))
    .expect("a profile trogonai can read")
}

fn start_run(
    profile: Option<&Store>,
    environment: &MapEnvironment,
    run: &RunRoute,
) -> (Result<StartupState, StartupStateError>, Arc<dyn FileSystem>) {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new().with_directory("/work"));
    let paths = ConfigPaths::in_home("/home/ada", "/work").expect("a workspace root");
    let state = block_on(load_startup_state_for_run(
        &paths,
        profile,
        Arc::clone(&files),
        environment,
        "default/model",
        trogonai_harness_config::steps::MaxAgentSteps::from_count(40),
        AuthMode::Local,
        None,
        run,
    ));
    (state, files)
}

fn model(id: &str) -> trogonai_harness_types::ModelId {
    trogonai_harness_types::ModelId::new(id).expect("valid model")
}

#[test]
fn startup_status_effort_and_diagnostics_agree_with_session_startup() {
    let environment = MapEnvironment::new();
    assert_eq!(status_for(&environment).unwrap().effort, ReasoningEffort::Auto);
    for (settings, expected, malformed) in [
        ("{}", "auto", false),
        (r#"{"effort":"xhigh"}"#, "xhigh", false),
        (
            r#"{"effort":"xhigh","workspaces":{"/work":{"effort":"low"}}}"#,
            "low",
            false,
        ),
        (
            r#"{"effort":"xhigh","workspaces":{"/work":{"effort":null}}}"#,
            "auto",
            false,
        ),
        (r#"{"effort":3}"#, "auto", true),
        ("{", "auto", true),
        (
            r#"{"effort":"xhigh","workspaces":{"/work":{"effort":3}}}"#,
            "xhigh",
            true,
        ),
    ] {
        let profile = profile_holding(settings);
        let status = status_with(Some(&profile), &environment).unwrap();
        let (state, _) = start_run(Some(&profile), &environment, &RunRoute::saved());
        let state = state.unwrap();
        assert_eq!(status.effort.label(), expected, "{settings}");
        assert_eq!(status.effort, state.effort, "{settings}");
        assert_eq!(status.config_diagnostics, state.config_diagnostics, "{settings}");
        assert_eq!(
            status
                .config_diagnostics
                .iter()
                .any(|diagnostic| diagnostic.cause()
                    == trogonai_harness_config::ConfigDiagnosticCause::MalformedSettings),
            malformed,
            "{settings}: {:?}",
            status.config_diagnostics
        );
    }
}

#[test]
fn startup_keeps_direct_review_authority_separate_from_the_turn_credential() {
    let profile = profile_holding(r#"{"review_model":"typesafeai/jev"}"#);
    let environment = MapEnvironment::new()
        .with("TYPESAFE_API_KEY", "scripted-typesafe-authority")
        .with("TYPESAFE_BASE_URL", "http://localhost:1234/v1/systemone");
    let (state, _) = start_run(Some(&profile), &environment, &RunRoute::saved());
    let state = state.expect("explicit review authority reaches startup");
    assert!(state.credential.is_none());
    let trogonai_harness_config::ReviewBackend::DirectTypeSafeJev(account) = state.review_backend else {
        panic!("the profile selects direct Jev review");
    };
    assert_eq!(account.endpoint(), "http://localhost:1234/v1/systemone");
    let environment = environment.with("TROGONAI_AGENT_REVIEW_MODEL", "custom/reviewer");
    let (state, _) = start_run(Some(&profile), &environment, &RunRoute::saved());
    assert_eq!(
        state.unwrap().review_backend,
        trogonai_harness_config::ReviewBackend::GatewayChat(model("custom/reviewer"))
    );
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the guidance a person reads when no model is selected is the contract under test"
    )
)]
fn a_run_on_a_provider_with_nothing_saved_and_no_run_model_is_refused_with_guidance() {
    for environment in [
        MapEnvironment::new().with("TROGONAI_AGENT_PROVIDER", "codex"),
        MapEnvironment::new()
            .with("TROGONAI_AGENT_PROVIDER", "codex")
            .with("TROGONAI_AGENT_MODEL", " \t "),
    ] {
        let (refused, _) = start_run(None, &environment, &RunRoute::saved());
        let error = refused.expect_err("no model to run on");
        assert!(
            matches!(
                error,
                StartupStateError::ProviderSelection(ProviderSelectionError::CodexModelNotSelected)
            ),
            "{error:?}"
        );
        assert!(error.to_string().contains("--model or TROGONAI_AGENT_MODEL"));
    }

    let grok = profile_holding(r#"{"provider":"grok"}"#);
    let (refused, _) = start_run(Some(&grok), &MapEnvironment::new(), &RunRoute::saved());
    assert!(matches!(
        refused,
        Err(StartupStateError::ProviderSelection(
            ProviderSelectionError::GrokModelNotSelected
        ))
    ));
}

#[test]
fn a_launch_provider_and_model_route_one_run_without_touching_the_saved_preference() {
    let gateway_only = profile_holding(r#"{"models":{"gateway":"gateway/saved"}}"#);
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_MODEL", "gpt-env");

    let (flag, files) = start_run(
        Some(&gateway_only),
        &environment,
        &RunRoute::saved()
            .on_provider(ProviderId::Codex)
            .with_model(model("gpt-flag")),
    );
    let flag = flag.expect("the launch model stands in for the missing Codex model");
    assert_eq!(flag.active_provider, ProviderId::Codex);
    assert_eq!(
        flag.configured_model, "gpt-flag",
        "the flag outranks TROGONAI_AGENT_MODEL"
    );
    assert!(
        block_on(files.metadata(std::path::Path::new("/work/.trogonai-agent/settings.json"))).is_err(),
        "the run route is not written back"
    );

    let (env_only, _) = start_run(
        Some(&gateway_only),
        &environment,
        &RunRoute::saved().on_provider(ProviderId::Codex),
    );
    let env_only = env_only.expect("TROGONAI_AGENT_MODEL stands in for the missing Codex model");
    assert_eq!(env_only.active_provider, ProviderId::Codex);
    assert_eq!(env_only.configured_model, "gpt-env");
    assert_eq!(env_only.selected_model, "gpt-env");

    let (saved_gateway, _) = start_run(Some(&gateway_only), &environment, &RunRoute::saved());
    let saved_gateway = saved_gateway.expect("the saved route still starts");
    assert_eq!(saved_gateway.active_provider, ProviderId::Gateway);
    assert_eq!(saved_gateway.configured_model, "gateway/saved");

    let codex_saved = profile_holding(r#"{"models":{"codex":"gpt-saved"}}"#);
    let (preferred, _) = start_run(
        Some(&codex_saved),
        &MapEnvironment::new(),
        &RunRoute::saved()
            .on_provider(ProviderId::Codex)
            .with_model(model("gpt-flag")),
    );
    assert_eq!(
        preferred.expect("a saved Codex model").configured_model,
        "gpt-saved",
        "a provider's saved preference stays its own"
    );
}

#[test]
fn a_launch_on_an_unknown_connection_is_refused() {
    let (refused, _) = start_run(
        None,
        &MapEnvironment::new(),
        &RunRoute::saved()
            .on_provider(ProviderId::parse("local").expect("a connection name"))
            .with_model(model("m")),
    );
    assert!(matches!(
        refused,
        Err(StartupStateError::ProviderBind(
            ProviderBindError::UnknownConfiguredProvider
        ))
    ));
}

#[test]
fn status_says_where_the_model_came_from() {
    assert_eq!(
        status_for(&MapEnvironment::new())
            .expect("gateway default")
            .model_origin,
        ModelOrigin::Default
    );
    let from_env = status_for(
        &MapEnvironment::new()
            .with("TROGONAI_AGENT_PROVIDER", "codex")
            .with("TROGONAI_AGENT_MODEL", "gpt-env"),
    )
    .expect("TROGONAI_AGENT_MODEL stands in");
    assert_eq!(from_env.model_origin, ModelOrigin::Environment);
    assert_eq!(from_env.provider, ProviderId::Codex);

    let codex_saved = profile_holding(r#"{"provider":"codex","models":{"codex":"gpt-saved"}}"#);
    let saved = status_with(Some(&codex_saved), &MapEnvironment::new()).expect("a saved Codex model");
    assert_eq!(saved.model_origin, ModelOrigin::Settings);
    assert_eq!(saved.provider, ProviderId::Codex);
    assert_eq!(
        status_with(
            Some(&codex_saved),
            &MapEnvironment::new().with("TROGONAI_AGENT_MODEL", "gpt-env")
        )
        .expect("TROGONAI_AGENT_MODEL over a saved model")
        .model_origin,
        ModelOrigin::Environment
    );
}

#[test]
fn fast_mode_defaults_on_for_gateway_with_the_compiled_default_model() {
    let resolved = resolve_startup_fast_mode(
        ProviderId::Gateway,
        ConfigSource::CompiledDefault,
        None,
        ConfigSource::CompiledDefault,
        None,
        ConfigSource::CompiledDefault,
    );
    assert!(resolved.enabled);
    assert!(resolved.model_bound);
}

#[test]
fn a_libtrogonai_startup_state_skips_settings_and_credentials() {
    let state = load_libtrogonai_startup_state(
        "/work",
        "model-id",
        trogonai_harness_config::steps::MaxAgentSteps::Unbounded,
    )
    .expect("a valid workspace root");
    assert_eq!(state.selected_model, "model-id");
    assert!(!state.context_enabled);
    assert!(!state.auto_upgrade);
    assert!(!state.prompt_history_enabled);
    assert!(state.notes_review);
}

#[test]
fn an_expired_credential_answers_neither_a_key_nor_a_team() {
    let mut credential = SelectedCredential::new(
        trogonai_harness_types::Credential::new("token").expect("a non-empty token"),
        trogonai_harness_types::CredentialSource::AiGatewayApiKey,
    );
    credential.team_id = Some("team-1".to_string());
    credential.refresh_after = Some(UnixMillis::new(100));
    let state = StartupState {
        credential: Some(credential),
        ..default_state_for_test()
    };

    assert_eq!(state.api_key(UnixMillis::new(200)), None);
    assert_eq!(state.gateway_team(UnixMillis::new(200)), None);
    assert!(state.api_key(UnixMillis::new(50)).is_some());
}

fn default_state_for_test() -> StartupState {
    StartupState {
        saved_models: trogonai_harness_config::ModelPreferences::new(),
        service_tier: trogonai_harness_types::service_tier::ServiceTierSelection::default(),
        workspace_root: WorkspaceRoot::new("/work").expect("a workspace root"),
        workspace_access: WorkspaceAccess::empty(false),
        credential: None,
        credential_onboarding_skipped: false,
        session_titles: true,
        stored_key_status: StoredKeyReadStatus::default(),
        active_provider: ProviderId::Gateway,
        configured_providers: trogonai_harness_config::Registry::default(),
        selected_model: String::new(),
        configured_model: String::new(),
        model_source: ConfigSource::default(),
        permission_mode: PermissionMode::default(),
        review_backend: trogonai_harness_config::ReviewBackend::GatewayChat(
            trogonai_harness_types::ModelId::new(trogonai_harness_config::DEFAULT_REVIEW_MODEL)
                .expect("default reviewer model"),
        ),
        yolo_acknowledged: false,
        permission_rules: PermissionRuleSet::default(),
        permission_rules_unreadable: false,
        agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps::Unbounded,
        subagent_step_limit: trogonai_harness_config::steps::MaxAgentSteps::Unbounded,
        turn_tokens: Default::default(),
        running_subagent_limit: trogonai_harness_config::DEFAULT_RUNNING_SUBAGENTS,
        session_tokens: Default::default(),
        subagent_worktrees: true,
        project_notes: false,
        session_history: false,
        notes_review: false,
        prompt_cache_keepalive: false,
        max_tool_result_bytes: OutputLimit::DEFAULT,
        context_limits: Limits::default(),
        context_enabled: true,
        fast_mode: false,
        provider_routing: trogonai_harness_types::ProviderRouting::gateway_default(),
        slash_menu_categories: true,
        auto_upgrade: true,
        update_channel: Channel::default(),
        startup_scrollback: true,
        prompt_history_enabled: true,
        prompt_history_store_allowed: true,
        config_diagnostics: Vec::new(),
        effort: ReasoningEffort::default(),
        first_call_tool_choice: ToolChoice::default(),
        statusline_context: false,
        statusline_session: false,
        statusline_workspace: false,
        statusline_plan: false,
        collapse_tool_calls: false,
        notification_turn_end: false,
        notification_attention_required: false,
        notification_max: false,
        theme: None,
        theme_monitor_enabled: false,
        skill_symlink_authorities: trogonai_harness_skills::SymlinkAuthorities::default(),
        language_servers: None,
        language_server_timings: Default::default(),
    }
}

#[test]
fn an_embedded_run_starts_with_the_session_token_ceiling_its_settings_state() {
    let state = embedded_state_with_settings(Some(r#"{"max_session_tokens": 1500}"#), None);
    assert_eq!(
        state.session_tokens,
        trogonai_harness_config::MaxSessionTokens::from_count(1500)
    );
    let unset = embedded_state_with_settings(None, None);
    assert_eq!(
        unset.session_tokens,
        trogonai_harness_config::MaxSessionTokens::Unbounded
    );
}

#[test]
fn the_session_token_ceiling_environment_override_wins_over_settings() {
    let settings = trogonai_harness_config::Settings {
        max_session_tokens: Some(trogonai_harness_config::MaxSessionTokens::from_count(3)),
        ..trogonai_harness_config::Settings::default()
    };
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_MAX_SESSION_TOKENS", "7000");
    assert_eq!(
        resolve_preferences(
            &settings,
            &environment,
            trogonai_harness_config::steps::MaxAgentSteps::Unbounded
        )
        .session_tokens,
        trogonai_harness_config::MaxSessionTokens::from_count(7000)
    );
}
