use super::*;
use crate::context_limits::{Limit, LimitSource, Name, Resolved};
use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_permissions::PermissionRule;

fn gateway_model(name: &str) -> ModelPreferences {
    let mut models = ModelPreferences::new();
    models
        .set(
            ProviderId::Gateway,
            SettingsModel::new(name).expect("a plain model name is one a file can hold"),
        )
        .expect("gateway fits");
    models
}

fn rules(pattern: &str, action: PermissionAction) -> Option<PermissionRuleSet> {
    Some(PermissionRuleSet::new(vec![PermissionRule::new(
        "edit", pattern, action,
    )]))
}

#[test]
fn a_file_that_says_nothing_takes_nothing_away() {
    let mut merged = Settings {
        models: gateway_model("alpha"),
        fast_mode: Some(true),
        ..Settings::new()
    };
    merged.merge(Settings::new()).expect("empty merge fits");

    assert_eq!(merged.active_model().map(SettingsModel::as_str), Some("alpha"));
    assert_eq!(merged.fast_mode, Some(true));
}

#[test]
fn the_stronger_file_decides_what_both_of_them_stated() {
    let mut merged = Settings {
        models: gateway_model("alpha"),
        permission_mode: Some(PermissionMode::Ask),
        fast_mode: Some(true),
        ..Settings::new()
    };
    merged
        .merge(Settings {
            models: gateway_model("beta"),
            permission_mode: Some(PermissionMode::Yolo),
            ..Settings::new()
        })
        .expect("merge fits");

    assert_eq!(merged.active_model().map(SettingsModel::as_str), Some("beta"));
    assert_eq!(merged.permission_mode, Some(PermissionMode::Yolo));
    assert_eq!(
        merged.fast_mode,
        Some(true),
        "a setting only the weaker file stated is still stated"
    );
}

#[test]
fn a_file_that_states_any_rule_states_all_of_them() {
    let mut merged = Settings {
        permission_rules: rules("src/**", PermissionAction::Allow),
        ..Settings::new()
    };
    merged
        .merge(Settings {
            permission_rules: rules("docs/**", PermissionAction::Deny),
            ..Settings::new()
        })
        .expect("merge fits");

    let set = merged.permission_rules.expect("the stronger file stated rules");
    assert_eq!(set.rules().len(), 1);
    assert_eq!(set.rules()[0].pattern.as_str(), "docs/**");
}

#[test]
fn a_file_with_no_rules_at_all_leaves_the_rules_underneath_in_force() {
    let mut merged = Settings {
        permission_rules: rules("src/**", PermissionAction::Allow),
        ..Settings::new()
    };
    merged.merge(Settings::new()).expect("empty merge fits");

    let set = merged.permission_rules.expect("the weaker file stated rules");
    assert_eq!(set.rules()[0].pattern.as_str(), "src/**");
}

#[test]
fn a_file_stating_no_rule_at_all_is_told_apart_from_one_stating_none() {
    let mut merged = Settings {
        permission_rules: rules("src/**", PermissionAction::Allow),
        ..Settings::new()
    };
    merged
        .merge(Settings {
            permission_rules: Some(PermissionRuleSet::default()),
            ..Settings::new()
        })
        .expect("merge fits");

    let set = merged.permission_rules.expect("the stronger file stated rules");
    assert!(set.rules().is_empty(), "a file that cleared its rules cleared them");
}

#[test]
fn a_layer_is_recorded_as_deciding_only_what_it_stated() {
    let mut sources = ConfigSources::new();
    Settings {
        models: gateway_model("alpha"),
        effort: Some(ReasoningEffort::Auto),
        ..Settings::new()
    }
    .state_sources(&mut sources, ConfigSource::UserGlobal);

    assert_eq!(sources.of(SourcedSetting::Model), ConfigSource::UserGlobal);
    assert_eq!(sources.model_of(ProviderId::Gateway), ConfigSource::UserGlobal);
    assert_eq!(sources.of(SourcedSetting::Effort), ConfigSource::UserGlobal);
    assert_eq!(sources.of(SourcedSetting::FastMode), ConfigSource::CompiledDefault);
}

#[test]
fn the_last_layer_to_state_a_setting_is_the_one_reported_for_it() {
    let mut sources = ConfigSources::new();
    Settings {
        models: gateway_model("alpha"),
        fast_mode: Some(false),
        ..Settings::new()
    }
    .state_sources(&mut sources, ConfigSource::UserGlobal);
    Settings {
        models: gateway_model("beta"),
        ..Settings::new()
    }
    .state_sources(&mut sources, ConfigSource::ProcessOverride);

    assert_eq!(sources.of(SourcedSetting::Model), ConfigSource::ProcessOverride);
    assert_eq!(
        sources.of(SourcedSetting::FastMode),
        ConfigSource::UserGlobal,
        "a stronger layer that said nothing about a setting did not decide it"
    );
}

#[test]
fn every_setting_with_a_reported_source_can_be_stated() {
    for setting in SourcedSetting::ALL {
        assert!(
            !Settings::new().states(setting),
            "{setting:?} is stated by a file that states nothing"
        );
    }
}

#[test]
fn a_flag_this_run_carries_outranks_what_the_file_said() {
    let mut overrides = Overrides::default();
    overrides.set(
        Name::SkillFileBytes,
        Resolved {
            limit: Limit::Bytes(1024),
            source: LimitSource::UserGlobal,
        },
    );
    let settings = Settings {
        context_limits: overrides,
        ..Settings::new()
    };

    let from_file = settings.resolve_context_limits(&[]);
    assert_eq!(from_file.get(Name::SkillFileBytes).limit, Limit::Bytes(1024));

    let from_flag = settings.resolve_context_limits(&[LimitOverride {
        name: Name::SkillFileBytes,
        limit: Limit::Bytes(4096),
    }]);
    assert_eq!(from_flag.get(Name::SkillFileBytes).limit, Limit::Bytes(4096));
    assert_eq!(from_flag.get(Name::SkillFileBytes).source, LimitSource::CommandLine);
}

#[test]
fn a_limit_nobody_stated_is_the_one_trogonai_ships_with() {
    let limits = Settings::new().resolve_context_limits(&[]);
    for name in Name::ALL {
        assert_eq!(limits.get(name), Limits::default().get(name));
    }
}

#[test]
fn review_backend_is_typed_at_the_config_boundary() {
    let mut settings = Settings::new();
    assert_eq!(
        settings.review_backend(),
        ReviewBackend::GatewayChat(ModelId::new(DEFAULT_REVIEW_MODEL).unwrap())
    );

    settings.review_model = Some(SettingsModel::new("typesafeai/jev").unwrap());
    assert_eq!(settings.review_backend(), ReviewBackend::GatewayEvaluationJev);
    settings.review_model = Some(SettingsModel::new("typesafe-ai/jev").unwrap());
    assert_eq!(settings.review_backend(), ReviewBackend::GatewayEvaluationJev);
}

fn order(slugs: &[&str]) -> ProviderOrder {
    ProviderOrder::from_slugs(slugs.iter().copied()).unwrap()
}

#[test]
fn a_stronger_file_replaces_the_provider_order_and_an_empty_one_clears_it() {
    let mut settings = Settings {
        provider_order: Some(order(&["azure"])),
        provider_strict: Some(true),
        ..Settings::new()
    };
    settings
        .merge(Settings {
            provider_order: Some(order(&["bedrock", "anthropic"])),
            ..Settings::new()
        })
        .unwrap();
    assert_eq!(
        settings.provider_routing(),
        ProviderRouting::new(order(&["bedrock", "anthropic"]), true)
    );

    settings
        .merge(Settings {
            provider_order: Some(ProviderOrder::none()),
            provider_strict: Some(false),
            ..Settings::new()
        })
        .unwrap();
    assert!(settings.provider_routing().is_gateway_default());
    assert!(!settings.provider_routing().strict());
}

#[test]
fn provider_routing_environment_overrides_win_only_when_they_read() {
    let mut settings = Settings {
        provider_order: Some(order(&["azure"])),
        ..Settings::new()
    };
    let environment = trogonai_harness_host::MapEnvironment::new()
        .with("TROGONAI_AGENT_PROVIDER_ORDER", "bedrock, vertexAnthropic")
        .with("TROGONAI_AGENT_PROVIDER_STRICT", " YES ");
    apply_provider_routing_env_override(&mut settings, &environment);
    assert_eq!(
        settings.provider_routing(),
        ProviderRouting::new(order(&["bedrock", "vertexAnthropic"]), true)
    );

    let invalid = trogonai_harness_host::MapEnvironment::new()
        .with("TROGONAI_AGENT_PROVIDER_ORDER", "bedrock,bedrock")
        .with("TROGONAI_AGENT_PROVIDER_STRICT", "maybe");
    apply_provider_routing_env_override(&mut settings, &invalid);
    assert_eq!(
        settings.provider_routing(),
        ProviderRouting::new(order(&["bedrock", "vertexAnthropic"]), true)
    );
}

#[test]
fn direct_review_requires_jev_and_an_explicit_nonblank_typesafe_key() {
    let environment = trogonai_harness_host::MapEnvironment::new()
        .with("TYPESAFE_API_KEY", "scripted-typesafe-authority")
        .with("TYPESAFE_BASE_URL", "http://localhost:1234/v1/systemone");
    let mut settings = Settings::new();
    assert_eq!(
        settings.review_backend_with_environment(&environment),
        settings.review_backend()
    );
    settings.review_model = Some(SettingsModel::new("custom/reviewer").unwrap());
    assert_eq!(
        settings.review_backend_with_environment(&environment),
        settings.review_backend()
    );
    for alias in ["typesafeai/jev", "typesafe-ai/jev"] {
        settings.review_model = Some(SettingsModel::new(alias).unwrap());
        let ReviewBackend::DirectTypeSafeJev(account) = settings.review_backend_with_environment(&environment) else {
            panic!("an explicitly selected Jev account must route directly");
        };
        assert_eq!(account.endpoint(), "http://localhost:1234/v1/systemone");
        assert_eq!(account.credential().expose(), "scripted-typesafe-authority");
        assert!(!format!("{account:?}").contains("scripted-typesafe-authority"));
        for environment in [
            trogonai_harness_host::MapEnvironment::new(),
            trogonai_harness_host::MapEnvironment::new().with("TYPESAFE_API_KEY", " \t\r\n"),
        ] {
            assert_eq!(
                settings.review_backend_with_environment(&environment),
                ReviewBackend::GatewayEvaluationJev
            );
        }
    }
    let account = TypeSafeReviewAccount::from_environment(
        &trogonai_harness_host::MapEnvironment::new().with("TYPESAFE_API_KEY", " scripted-only "),
    )
    .unwrap();
    assert_eq!(account.endpoint(), "https://api.typesafe.ai/v1/systemone");
    assert_eq!(account.credential().expose(), " scripted-only ");
}

#[test]
fn review_model_environment_override_wins_when_valid() {
    let mut settings = Settings {
        review_model: Some(SettingsModel::new("profile/reviewer").unwrap()),
        ..Settings::new()
    };
    let environment =
        trogonai_harness_host::MapEnvironment::new().with("TROGONAI_AGENT_REVIEW_MODEL", " process/reviewer ");
    apply_review_model_env_override(&mut settings, &environment);
    assert_eq!(
        settings.review_model.as_ref().map(SettingsModel::as_str),
        Some("process/reviewer")
    );

    let invalid = trogonai_harness_host::MapEnvironment::new().with("TROGONAI_AGENT_REVIEW_MODEL", "bad\nmodel");
    apply_review_model_env_override(&mut settings, &invalid);
    assert_eq!(
        settings.review_model.as_ref().map(SettingsModel::as_str),
        Some("process/reviewer")
    );
}
