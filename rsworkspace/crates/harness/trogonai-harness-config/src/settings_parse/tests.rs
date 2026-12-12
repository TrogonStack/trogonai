use super::*;
use crate::context_limits::{Limit, Name};
use crate::diagnostics::ConfigDiagnosticCause;
use serde_json::json;
use trogonai_harness_types::service_tier::ServiceTierPreference;

fn profile() -> SettingsReader {
    SettingsReader::new(SettingsLayer::Profile)
}

fn project() -> SettingsReader {
    SettingsReader::new(SettingsLayer::Project)
}

#[test]
fn a_file_that_states_nothing_states_nothing() {
    let settings = profile().read(&json!({})).expect("an empty object reads");
    assert_eq!(settings, Settings::new());
}

#[test]
fn a_settings_file_that_is_not_a_document_of_settings_is_refused() {
    assert_eq!(profile().read(&json!([])).unwrap_err(), SettingsParseError::NotAnObject);
    assert_eq!(
        profile().read_json("not json").unwrap_err(),
        SettingsParseError::NotJson
    );
}

#[test]
fn a_person_writing_their_own_file_may_state_anything_in_it() {
    let settings = profile()
        .read_json(
            r#"{
                    "model": "alpha",
                    "permission_mode": "yolo",
                    "effort": "high",
                    "fast_mode": true,
                    "collapse_tool_calls": true,
                    "update_channel": "dev",
                    "statusLine": { "session": false, "workspace": true, "plan": true },
                    "notifications": { "max": true },
                    "prompt_history": { "enabled": false },
                    "context": false,
                    "max_agent_steps": 12
                }"#,
        )
        .expect("every value in it is one trogonai knows");

    assert_eq!(settings.active_model().expect("a model").as_str(), "alpha");
    assert_eq!(settings.permission_mode, Some(PermissionMode::Yolo));
    assert_eq!(settings.fast_mode, Some(true));
    assert_eq!(settings.collapse_tool_calls, Some(true));
    assert_eq!(settings.update_channel, Some(Channel::Dev));
    assert_eq!(settings.statusline_session, Some(false));
    assert_eq!(settings.statusline_workspace, Some(true));
    assert_eq!(settings.statusline_plan, Some(true));
    assert_eq!(
        settings.statusline_context, None,
        "a grouping states only the keys it holds"
    );
    assert_eq!(settings.notification_max, Some(true));
    assert_eq!(settings.prompt_history_enabled, Some(false));
    assert_eq!(settings.context, Some(false));
    assert_eq!(settings.max_agent_steps, Some(MaxAgentSteps::from_count(12)));
}

#[test]
fn a_committed_file_states_the_project_and_not_the_person_reading_it() {
    let document = json!({ "model": "alpha", "context": false, "max_agent_steps": 3 });

    let settings = project().read(&document).expect("the file reads");

    assert!(settings.active_model().is_none(), "the model is the person's to choose");
    assert_eq!(settings.context, Some(false));
    assert_eq!(settings.max_agent_steps, Some(MaxAgentSteps::from_count(3)));
}

#[test]
fn a_committed_file_is_not_refused_for_holding_something_it_may_not_state() {
    let document = json!({ "permission_mode": "not a mode", "skill_match_fuzzy": true });
    assert!(project().read(&document).is_ok());
}

#[test]
fn a_value_of_the_wrong_kind_is_refused_by_the_key_that_holds_it() {
    let cases = [
        (json!({ "model": 7 }), "model"),
        (json!({ "fast_mode": "yes" }), "fast_mode"),
        (json!({ "max_agent_steps": "12" }), "max_agent_steps"),
        (json!({ "statusLine": "on" }), "statusLine"),
        (json!({ "notifications": true }), "notifications"),
        (json!({ "prompt_history": 1 }), "prompt_history"),
    ];
    for (document, key) in cases {
        match profile().read(&document).unwrap_err() {
            SettingsParseError::WrongType { key: named, .. } => assert_eq!(named, key),
            other => panic!("{document} was refused as {other:?}"),
        }
    }
}

#[test]
fn a_word_that_names_nothing_is_refused_by_the_key_that_holds_it() {
    let cases = [
        (json!({ "permission_mode": "always" }), "permission_mode"),
        (json!({ "update_channel": "nightly" }), "update_channel"),
        (json!({ "credential_source": "somewhere" }), "credential_source"),
    ];
    for (document, key) in cases {
        match profile().read(&document).unwrap_err() {
            SettingsParseError::UnknownValue { key: named, .. } => assert_eq!(named, key),
            other => panic!("{document} was refused as {other:?}"),
        }
    }
}

#[test]
fn a_model_a_file_cannot_hold_is_refused_as_a_model_and_not_as_a_shape() {
    let error = profile().read(&json!({ "model": "alpha\n" })).unwrap_err();
    assert_eq!(error, SettingsParseError::Model);
    assert_eq!(error.cause(), ConfigDiagnosticCause::InvalidModelId);
}

#[test]
fn review_model_is_profile_owned_and_validated() {
    let settings = profile()
        .read(&json!({ "review_model": " typesafeai/jev " }))
        .expect("a valid reviewer model");
    assert_eq!(
        settings.review_model.as_ref().map(SettingsModel::as_str),
        Some("typesafeai/jev")
    );
    assert_eq!(
        profile().read(&json!({ "review_model": false })).unwrap_err(),
        SettingsParseError::WrongType {
            key: "review_model",
            expected: "not text",
        }
    );
    assert!(profile().read(&json!({ "review_model": "bad\nmodel" })).is_err());

    let project_settings = project()
        .read(&json!({ "review_model": "project/reviewer" }))
        .expect("project-only exclusions do not invalidate the document");
    assert!(project_settings.review_model.is_none());
}

#[test]
fn a_project_may_steer_gateway_providers_and_a_bad_list_is_refused() {
    let settings = project()
        .read(&json!({ "provider_order": ["bedrock", "vertexAnthropic"], "provider_strict": true }))
        .expect("routing is project-safe");
    assert_eq!(
        settings.provider_routing(),
        trogonai_harness_types::ProviderRouting::new(
            ProviderOrder::from_slugs(["bedrock", "vertexAnthropic"]).unwrap(),
            true
        )
    );
    let cleared = profile()
        .read(&json!({ "provider_order": [] }))
        .expect("an empty order is a statement");
    assert_eq!(cleared.provider_order, Some(ProviderOrder::none()));

    for document in [
        json!({ "provider_order": "bedrock" }),
        json!({ "provider_order": [1] }),
        json!({ "provider_order": ["bedrock", "bedrock"] }),
        json!({ "provider_order": ["a", "b", "c", "d", "e", "f", "g", "h", "i"] }),
        json!({ "provider_strict": "yes" }),
    ] {
        assert!(profile().read(&document).is_err(), "{document} was taken");
    }
}

#[test]
fn a_setting_trogonai_retired_is_reported_as_retired_and_not_as_a_broken_file() {
    let error = profile().read(&json!({ "skill_match_fuzzy": true })).unwrap_err();
    assert_eq!(error, SettingsParseError::RetiredSkillMatchFuzzy);
    assert_eq!(error.cause(), ConfigDiagnosticCause::RetiredSkillMatchFuzzy);
}

#[test]
fn a_limit_that_is_not_a_limit_is_reported_as_a_limit_and_not_as_a_broken_file() {
    let error = profile()
        .read(&json!({ "context_limits": { "unknown_limit": 10 } }))
        .unwrap_err();
    assert_eq!(error.cause(), ConfigDiagnosticCause::InvalidContextLimits);
}

#[test]
fn limits_a_file_states_are_the_limits_it_states() {
    let settings = profile()
        .read(&json!({ "context_limits": { "skill_file_bytes": 2048 } }))
        .expect("a documented limit with a number reads");
    assert_eq!(
        settings
            .context_limits
            .get(Name::SkillFileBytes)
            .expect("the file stated it")
            .limit,
        Limit::Bytes(2048)
    );
}

#[test]
fn asking_for_no_particular_effort_is_asking_for_whatever_the_model_does() {
    let settings = profile().read(&json!({ "effort": null })).expect("a stated null reads");
    assert_eq!(settings.effort, Some(ReasoningEffort::Auto));

    assert!(matches!(
        profile().read(&json!({ "effort": 3 })).unwrap_err(),
        SettingsParseError::WrongType { key: "effort", .. }
    ));
}

#[test]
fn a_tool_choice_trogonai_does_not_know_is_left_unstated_rather_than_refused() {
    let settings = profile()
        .read(&json!({ "first_call_tool_choice": "  auto  " }))
        .expect("a padded choice reads");
    assert_eq!(settings.first_call_tool_choice, Some(ToolChoice::Auto));

    for raw in ["", "required", "write_file", "sometimes"] {
        let settings = profile()
            .read(&json!({ "first_call_tool_choice": raw }))
            .expect("a choice nobody can make reads as one nobody made");
        assert_eq!(settings.first_call_tool_choice, None, "{raw:?}");
    }

    let settings = profile()
        .read(&json!({ "first_call_tool_choice": "NONE" }))
        .expect("a standing choice reads");
    assert_eq!(settings.first_call_tool_choice, Some(ToolChoice::None));
}

#[test]
fn what_this_run_passed_in_may_group_its_settings_loosely() {
    let document = json!({ "statusLine": "on" });
    assert!(profile().read(&document).is_err());
    assert!(profile().tolerating_non_object_containers().read(&document).is_ok());
}

#[test]
fn one_action_can_cover_every_call_there_is() {
    let settings = profile()
        .read(&json!({ "permission": "deny" }))
        .expect("one action reads");

    let rules = settings.permission_rules.expect("the file stated rules");
    assert_eq!(rules.rules().len(), 1);
    assert_eq!(rules.rules()[0].permission.as_str(), "*");
    assert_eq!(rules.rules()[0].pattern.as_str(), "*");
    assert_eq!(rules.rules()[0].action, PermissionAction::Deny);
}

#[test]
fn an_action_named_for_a_permission_covers_every_target_of_it() {
    let settings = profile()
        .read(&json!({ "permission": { " edit ": "allow" } }))
        .expect("one action per permission reads");

    let rules = settings.permission_rules.expect("the file stated rules");
    assert_eq!(rules.rules()[0].permission.as_str(), "edit");
    assert_eq!(rules.rules()[0].pattern.as_str(), "*");
    assert_eq!(rules.rules()[0].action, PermissionAction::Allow);
}

#[test]
fn an_action_named_for_a_target_covers_that_target_alone() {
    let settings = profile()
        .read(&json!({ "permission": { "edit": { "src/**": "allow", "docs/**": "deny" } } }))
        .expect("one action per target reads");

    let rules = settings.permission_rules.expect("the file stated rules");
    assert_eq!(rules.rules().len(), 2);
    assert_eq!(rules.rules()[0].pattern.as_str(), "src/**");
    assert_eq!(rules.rules()[0].action, PermissionAction::Allow);
    assert_eq!(rules.rules()[1].pattern.as_str(), "docs/**");
    assert_eq!(rules.rules()[1].action, PermissionAction::Deny);
}

#[test]
fn a_rule_about_nothing_or_saying_nothing_is_refused() {
    for document in [
        json!({ "permission": { "   ": "allow" } }),
        json!({ "permission": { "edit": "maybe" } }),
        json!({ "permission": { "edit": { "src/**": 1 } } }),
        json!({ "permission": [] }),
    ] {
        assert!(profile().read(&document).is_err(), "{document} was read as a rule");
    }
}

#[test]
fn a_file_that_states_no_rule_at_all_is_told_apart_from_one_stating_none() {
    let stated_none = profile()
        .read(&json!({ "permission": {} }))
        .expect("an empty set reads");
    assert_eq!(stated_none.permission_rules, Some(PermissionRuleSet::default()));
    assert_eq!(
        profile().read(&json!({})).expect("nothing reads").permission_rules,
        None
    );
}

#[test]
fn the_keys_a_retired_sandbox_left_behind_are_read_as_nothing_at_all() {
    let settings = profile()
        .read(&json!({
            "sandbox": { "legacy": true },
            "statusLine": { "sandbox": "legacy", "context": true }
        }))
        .expect("keys trogonai no longer reads state nothing whatever they hold");
    assert_eq!(settings.statusline_context, Some(true));
}

#[test]
fn a_child_sessions_step_cap_is_read_apart_from_the_runs_own() {
    let settings = profile()
        .read(&json!({ "max_agent_steps": 40, "max_subagent_steps": 6 }))
        .expect("two step caps are two settings");
    assert_eq!(settings.max_agent_steps, Some(MaxAgentSteps::from_count(40)));
    assert_eq!(settings.max_subagent_steps, Some(MaxAgentSteps::from_count(6)));

    let unstated = profile()
        .read(&json!({ "max_agent_steps": 40 }))
        .expect("a file that caps only the run");
    assert_eq!(unstated.max_subagent_steps, None);
}

#[test]
fn a_running_children_cap_is_read_where_zero_is_no_cap_and_a_negative_one_is_refused() {
    let settings = profile()
        .read(&json!({ "max_running_subagents": 3 }))
        .expect("a running cap reads");
    assert_eq!(
        settings.max_running_subagents,
        Some(crate::MaxRunningSubagents::from_count(3))
    );
    let unbounded = profile()
        .read(&json!({ "max_running_subagents": 0 }))
        .expect("zero reads");
    assert_eq!(
        unbounded.max_running_subagents,
        Some(crate::MaxRunningSubagents::Unbounded)
    );
    assert_eq!(
        profile()
            .read(&json!({ "max_agent_steps": 4 }))
            .expect("a file that says nothing about running children")
            .max_running_subagents,
        None
    );
    assert!(profile().read(&json!({ "max_running_subagents": -1 })).is_err());
}

#[test]
fn a_session_token_ceiling_is_read_where_zero_is_no_ceiling_and_a_negative_one_is_refused() {
    let settings = profile()
        .read(&json!({ "max_session_tokens": 1500 }))
        .expect("a token ceiling reads");
    assert_eq!(
        settings.max_session_tokens,
        Some(crate::MaxSessionTokens::from_count(1500))
    );
    let unbounded = profile().read(&json!({ "max_session_tokens": 0 })).expect("zero reads");
    assert_eq!(unbounded.max_session_tokens, Some(crate::MaxSessionTokens::Unbounded));
    assert_eq!(
        profile()
            .read(&json!({ "max_agent_steps": 4 }))
            .expect("a file that says nothing about tokens")
            .max_session_tokens,
        None
    );
    assert!(profile().read(&json!({ "max_session_tokens": -1 })).is_err());
    assert!(profile().read(&json!({ "max_session_tokens": "1500" })).is_err());
}

#[test]
fn a_child_step_cap_of_zero_is_no_cap_and_a_negative_one_is_refused() {
    let settings = profile()
        .read(&json!({ "max_subagent_steps": 0 }))
        .expect("zero means unbounded here as it does for the run");
    assert_eq!(settings.max_subagent_steps, Some(MaxAgentSteps::Unbounded));
    assert!(profile().read(&json!({ "max_subagent_steps": -1 })).is_err());
}

#[test]
fn a_turn_token_budget_is_read_where_zero_is_no_cap_and_a_negative_one_is_refused() {
    let settings = profile()
        .read(&json!({ "max_turn_tokens": 200000 }))
        .expect("a token budget reads");
    assert_eq!(
        settings.max_turn_tokens,
        Some(crate::MaxTurnTokens::from_count(200_000))
    );
    let unbounded = profile().read(&json!({ "max_turn_tokens": 0 })).expect("zero reads");
    assert_eq!(unbounded.max_turn_tokens, Some(crate::MaxTurnTokens::Unbounded));
    let unstated = profile()
        .read(&json!({ "max_agent_steps": 4 }))
        .expect("a file that says nothing about tokens");
    assert_eq!(unstated.max_turn_tokens, None);
    assert!(profile().read(&json!({ "max_turn_tokens": -1 })).is_err());
}

#[test]
fn a_run_that_may_take_no_steps_at_all_may_take_as_many_as_it_needs() {
    let settings = profile().read(&json!({ "max_agent_steps": 0 })).expect("zero reads");
    assert_eq!(settings.max_agent_steps, Some(MaxAgentSteps::Unbounded));

    assert!(
        profile().read(&json!({ "max_agent_steps": -1 })).is_err(),
        "a negative number of steps is not a number of steps"
    );
}

#[test]
fn a_result_cap_smaller_than_trogonai_will_hold_a_result_to_is_refused() {
    assert!(profile().read(&json!({ "max_tool_result_bytes": 16 })).is_err());
    let settings = profile()
        .read(&json!({
            "max_tool_result_bytes": OutputLimit::MIN_CONFIGURED_BYTES,
        }))
        .expect("the smallest cap trogonai honours reads");
    assert_eq!(settings.max_tool_result_bytes, Some(OutputLimit::MIN_CONFIGURED_BYTES));
}
#[test]
fn ultrafast_is_an_explicit_optional_boolean_preference() {
    assert_eq!(profile().read(&json!({})).unwrap().service_tier, None);
    assert_eq!(
        profile().read(&json!({"ultrafast_mode":true})).unwrap().service_tier,
        Some(ServiceTierPreference::Ultrafast)
    );
    assert_eq!(
        profile().read(&json!({"ultrafast_mode":false})).unwrap().service_tier,
        Some(ServiceTierPreference::Off)
    );
    assert!(profile().read(&json!({"ultrafast_mode":"true"})).is_err());
    let mut settings = profile().read(&json!({"ultrafast_mode":true})).unwrap();
    settings
        .merge(profile().read(&json!({"ultrafast_mode":false})).unwrap())
        .unwrap();
    assert_eq!(settings.service_tier, Some(ServiceTierPreference::Off));
}

#[test]
fn a_deny_rule_can_say_what_to_do_instead() {
    let settings = profile()
        .read(&json!({ "permission": { "bash": {
            "git push *": { "action": "deny", "fix": " Open a pull request instead. " },
            "ls": "allow",
        } } }))
        .expect("a rule with a fix reads");

    let rules = settings.permission_rules.expect("the file stated rules");
    assert_eq!(rules.rules()[0].action, PermissionAction::Deny);
    assert_eq!(rules.rules()[0].fix.as_deref(), Some("Open a pull request instead."));
    assert_eq!(rules.rules()[1].fix, None);
}

#[test]
fn a_fix_that_could_not_be_shown_or_says_nothing_is_refused() {
    for document in [
        json!({ "permission": { "bash": { "ls": { "action": "allow", "fix": "never shown" } } } }),
        json!({ "permission": { "bash": { "ls": { "action": "ask", "fix": "never shown" } } } }),
        json!({ "permission": { "bash": { "rm *": { "action": "deny", "fix": "  " } } } }),
        json!({ "permission": { "bash": { "rm *": { "action": "deny", "fix": 1 } } } }),
        json!({ "permission": { "bash": { "rm *": { "action": "deny", "hint": "typo" } } } }),
        json!({ "permission": { "bash": { "rm *": { "fix": "no action" } } } }),
    ] {
        assert!(profile().read(&document).is_err(), "{document} was read as a rule");
    }
}
