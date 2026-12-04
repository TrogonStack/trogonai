use trogonai_harness_gateway::capabilities::{GatewayMetadata, ReasoningEfforts};

use serde_json::json;

use super::*;
use crate::wire::v1;

#[test]
fn restore_kind_only_load_replays_history() {
    assert!(RestoreKind::Load.replays_history());
    assert!(!RestoreKind::Reconnect.replays_history());
}

#[test]
fn same_session_id_compares_exactly() {
    assert!(same_session_id("release.2026.06", "release.2026.06"));
    assert!(!same_session_id("release.2026.06", "release.2026"));
}

#[test]
fn format_iso8601_produces_valid_format() {
    let result = format_iso8601(1_700_000_000_000);
    assert!(!result.is_empty());
    assert!(result.ends_with('Z'));
    assert!(result.contains('T'));
}

#[test]
fn format_iso8601_produces_known_timestamp() {
    assert_eq!(format_iso8601(0), "1970-01-01T00:00:00Z");
}

fn catalog_entry(id: &str) -> CatalogEntry {
    CatalogEntry {
        name: None,
        premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        id: trogonai_harness_types::ModelId::new(id).expect("valid model id"),
        model_type: "language".to_string(),
        released: 0,
        has_tool_use: false,
        has_reasoning: false,
        reasoning_efforts: Vec::new(),
        supports_fast_mode: false,
        has_vision: false,
        has_file_input: false,
        has_web_search: false,
        has_explicit_caching: false,
        has_implicit_caching: false,
        context_window: 0,
        max_tokens: 0,
        web_search_price: None,
    }
}

fn test_modes() -> Modes {
    Modes::new(
        trogonai_harness_types::ModeId::new("inspect").expect("valid mode id"),
        trogonai_harness_tooling::ReadOnlyTools::none(),
        [
            trogonai_harness_tooling::Mode::new(
                trogonai_harness_types::ModeId::new("review").expect("valid mode id"),
                "Review",
            )
            .described("Review changes"),
            trogonai_harness_tooling::Mode::new(
                trogonai_harness_types::ModeId::new("inspect").expect("valid mode id"),
                "Inspect",
            )
            .described("Inspect a workspace"),
        ],
    )
}

#[test]
fn model_config_option_falls_back_to_the_current_model_with_no_catalog() {
    let option = v1::config_option(&model_config_option("gpt-4", None));
    assert_eq!(option["id"], "model");
    assert_eq!(option["currentValue"], "gpt-4");
    assert_eq!(option["options"], json!([{"value": "gpt-4", "name": "gpt-4"}]));
}

#[test]
fn model_config_option_lists_every_cached_model_id() {
    let entries = [
        catalog_entry("anthropic/claude-opus-4.6"),
        catalog_entry("openai/gpt-4o"),
        catalog_entry("xai/grok-3"),
    ];
    let option = v1::config_option(&model_config_option("openai/gpt-4o", Some(&entries)));
    assert_eq!(option["currentValue"], "openai/gpt-4o");
    let names: Vec<&str> = option["options"]
        .as_array()
        .expect("array")
        .iter()
        .map(|entry| entry["value"].as_str().expect("string"))
        .collect();
    assert_eq!(names, vec!["anthropic/claude-opus-4.6", "openai/gpt-4o", "xai/grok-3"]);
}

#[test]
fn model_config_option_appends_the_current_model_when_the_catalog_lacks_it() {
    let entries = [catalog_entry("anthropic/claude-opus-4.6")];
    let option = v1::config_option(&model_config_option("custom/my-model", Some(&entries)));
    assert_eq!(option["currentValue"], "custom/my-model");
    let names: Vec<&str> = option["options"]
        .as_array()
        .expect("array")
        .iter()
        .map(|entry| entry["value"].as_str().expect("string"))
        .collect();
    assert_eq!(names, vec!["anthropic/claude-opus-4.6", "custom/my-model"]);
}

#[test]
fn mode_config_option_lists_every_mode_with_its_permission_mode() {
    let option = v1::config_option(&mode_config_option(&test_modes(), "inspect"));
    assert_eq!(option["id"], "mode");
    assert_eq!(option["currentValue"], "inspect");
    let options = option["options"].as_array().expect("array");
    assert_eq!(options.len(), 2);
    assert_eq!(options[0]["value"], "review");
    assert_eq!(options[0]["_meta"]["trogonai"]["permissionMode"], "ask");
    assert!(options.iter().all(|option| option.get("permissionMode").is_none()));
    assert_eq!(options[1]["value"], "inspect");
}

#[test]
fn shipped_mode_options_report_every_permission_in_schema_metadata() {
    let modes = trogonai_harness_tooling::builtin_mode_set(trogonai_harness_tooling::ReadOnlyTools::none());
    let option = v1::config_option(&mode_config_option(&modes, "full-access"));
    let options = option["options"].as_array().unwrap();
    assert_eq!(option["currentValue"], "full-access");
    assert_eq!(options.len(), 3);
    for (entry, (id, permission)) in options
        .iter()
        .zip([("auto", "auto"), ("ask", "ask"), ("full-access", "yolo")])
    {
        assert_eq!(entry["value"], id);
        assert_eq!(entry["_meta"]["trogonai"]["permissionMode"], permission);
        assert!(entry.get("permissionMode").is_none());
    }
}

#[test]
fn mode_summaries_preserve_configured_order() {
    let ids: Vec<String> = mode_summaries(&test_modes()).into_iter().map(|mode| mode.id).collect();
    assert_eq!(ids, ["review", "inspect"]);
}

#[test]
fn every_session_offers_exactly_these_slash_commands() {
    let commands = v1::slash_commands(SLASH_COMMANDS);
    let entries = commands.as_array().expect("array");
    let names: Vec<&str> = entries
        .iter()
        .map(|entry| entry["name"].as_str().expect("string"))
        .collect();
    assert_eq!(
        names,
        vec![
            "compact",
            "undo",
            "changes",
            "review",
            "clear",
            "reset",
            "help",
            "status",
            "model",
            "permissions",
            "allowlist",
            "rules",
            "settings",
            "credits",
            "mcp",
            "skills",
            "fast",
        ]
    );
    assert!(!names.contains(&"summary"));
}

#[test]
fn effort_config_option_lists_auto_first_and_the_current_value() {
    let efforts = [
        ReasoningEffort::Named(trogonai_harness_types::EffortName::new("low").expect("effort")),
        ReasoningEffort::Named(trogonai_harness_types::EffortName::new("high").expect("effort")),
    ];
    let option = v1::config_option(&effort_config_option(
        &efforts,
        &ReasoningEffort::Named(trogonai_harness_types::EffortName::new("high").expect("effort")),
    ));
    assert_eq!(option["id"], "effort");
    assert_eq!(option["category"], "thought_level");
    assert_eq!(option["currentValue"], "high");
    let options = option["options"].as_array().expect("array");
    assert_eq!(options[0]["value"], "auto");
}

#[test]
fn effort_config_option_appends_an_unadvertised_current_effort() {
    let efforts = [ReasoningEffort::Named(
        trogonai_harness_types::EffortName::new("low").expect("effort"),
    )];
    let current = ReasoningEffort::Named(trogonai_harness_types::EffortName::new("max").expect("effort"));

    let option = v1::config_option(&effort_config_option(&efforts, &current));

    let options = option["options"].as_array().expect("array");
    assert_eq!(options.len(), 3);
    assert_eq!(options[2]["value"], "max");
    assert_eq!(option["currentValue"], options[2]["value"]);
}

#[test]
fn effort_config_state_is_absent_without_selectable_levels() {
    let capabilities = Capabilities::for_model("fixed-reasoning-model");

    assert!(effort_config_state(&capabilities, &ReasoningEffort::Auto).is_none());
}

#[test]
fn effort_config_state_preserves_catalog_order_and_current_value() {
    let low = ReasoningEffort::Named(trogonai_harness_types::EffortName::new("low").expect("effort"));
    let high = ReasoningEffort::Named(trogonai_harness_types::EffortName::new("high").expect("effort"));
    let metadata = GatewayMetadata {
        reasoning: Reasoning::Selectable(ReasoningEfforts::new([low.clone(), high.clone()]).expect("levels")),
        ..GatewayMetadata::default()
    };
    let capabilities = Capabilities::resolve("selectable-model", Some(&metadata));

    let state = effort_config_state(&capabilities, &high).expect("selector");

    assert_eq!(state.efforts, vec![low, high.clone()]);
    assert_eq!(state.current, high);
}

#[test]
fn effort_supported_by_accepts_auto_and_advertised_names_only() {
    let efforts = [
        ReasoningEffort::Named(trogonai_harness_types::EffortName::new("low").expect("effort")),
        ReasoningEffort::Named(trogonai_harness_types::EffortName::new("high").expect("effort")),
    ];
    assert!(effort_supported_by(&efforts, &ReasoningEffort::Auto));
    assert!(effort_supported_by(
        &efforts,
        &ReasoningEffort::Named(trogonai_harness_types::EffortName::new("high").expect("effort"))
    ));
    assert!(!effort_supported_by(
        &efforts,
        &ReasoningEffort::Named(trogonai_harness_types::EffortName::new("max").expect("effort"))
    ));
}

#[test]
fn the_model_command_says_what_to_type_after_it() {
    let commands = v1::slash_commands(SLASH_COMMANDS);
    let model_entry = commands
        .as_array()
        .expect("array")
        .iter()
        .find(|entry| entry["name"] == "model")
        .expect("a model entry");
    assert_eq!(model_entry["input"], json!({"hint": "model name"}));
}

#[test]
fn provider_config_option_names_the_current_route() {
    let option = v1::config_option(&provider_config_option(
        ProviderId::Codex,
        &trogonai_harness_config::Registry::default(),
    ));
    assert_eq!(option["id"], "provider");
    assert_eq!(option["currentValue"], "codex");
    let values: Vec<&str> = option["options"]
        .as_array()
        .expect("array")
        .iter()
        .map(|entry| entry["value"].as_str().expect("string"))
        .collect();
    assert!(values.contains(&"gateway"));
    assert!(values.contains(&"codex"));
    if cfg!(target_arch = "wasm32") {
        assert!(!values.contains(&"grok"));
    } else {
        assert!(values.contains(&"grok"));
    }
}

#[test]
fn a_configured_provider_is_one_of_the_options_it_is_current_among() {
    // Nothing declares `wire`, and it is still what the session is on.
    let configured = ProviderId::parse("wire").expect("a configured provider");
    let option = v1::config_option(&provider_config_option(
        configured,
        &trogonai_harness_config::Registry::default(),
    ));
    let options = option["options"].as_array().expect("array");
    assert_eq!(
        options.last().expect("an option"),
        &json!({"value": "wire", "name": "wire"})
    );
}

#[test]
fn a_built_in_provider_is_listed_once() {
    let option = v1::config_option(&provider_config_option(
        ProviderId::Gateway,
        &trogonai_harness_config::Registry::default(),
    ));
    let listed = option["options"]
        .as_array()
        .expect("array")
        .iter()
        .filter(|entry| entry["value"] == "gateway")
        .count();
    assert_eq!(listed, 1);
}

#[test]
fn provider_config_option_offers_every_configured_provider_once() {
    let registry = trogonai_harness_config::Registry::default();
    let current = ProviderId::parse("anthropic").expect("a configured id");
    let option = v1::config_option(&provider_config_option(current, &registry));
    assert_eq!(option["currentValue"], "anthropic");
    let listed = option["options"]
        .as_array()
        .expect("array")
        .iter()
        .filter(|entry| entry["value"] == "anthropic")
        .count();
    assert_eq!(listed, 1);
    if !cfg!(target_arch = "wasm32") {
        let gateway_session = v1::config_option(&provider_config_option(ProviderId::Gateway, &registry));
        assert!(
            gateway_session["options"]
                .as_array()
                .expect("array")
                .iter()
                .any(|entry| entry["value"] == "anthropic")
        );
    }
}

#[test]
fn list_sessions_params_treat_missing_params_as_empty() {
    assert_eq!(
        parse_list_sessions_params(None).expect("ok"),
        ListSessionsParams::default()
    );
}

#[test]
fn list_sessions_params_refuse_a_relative_cwd() {
    let params = json!({"cwd": "relative/path"});
    assert_eq!(
        parse_list_sessions_params(Some(&params)),
        Err(ListSessionsParamsError::InvalidParams)
    );
}

#[test]
fn list_cursor_decodes_the_v1_wire_form() {
    let continuation = parse_list_cursor("v1:1700000000000:release.2026.06").expect("valid cursor");
    assert_eq!(continuation.updated_at_ms, UnixMillis::new(1_700_000_000_000));
    assert_eq!(continuation.id.as_str(), "release.2026.06");
}

#[test]
fn list_cursor_refuses_an_extra_field() {
    assert_eq!(
        parse_list_cursor("v1:1:id:extra"),
        Err(ListSessionsParamsError::InvalidParams)
    );
}
