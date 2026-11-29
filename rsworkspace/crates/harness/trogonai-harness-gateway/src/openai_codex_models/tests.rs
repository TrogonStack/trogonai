use super::*;
use trogonai_harness_upgrade::Version;

#[test]
fn codex_title_model_matches_provider_policy() {
    assert_eq!(TITLE_MODEL, "gpt-5.6-luna");
    assert_eq!(REVIEWER_MODEL, "gpt-5.6-luna");
}

#[test]
fn codex_catalog_parser_keeps_visible_api_models_and_live_capabilities() {
    let json = r#"{"models":[
          {"slug":"gpt-5.4-mini","visibility":"list","supported_in_api":true,"priority":7,"supported_reasoning_levels":[{"effort":"low"},{"effort":"high"}],"additional_speed_tiers":[],"input_modalities":["text","image"],"context_window":272000},
          {"slug":"hidden","visibility":"hide","supported_in_api":true,"priority":8,"supported_reasoning_levels":[],"additional_speed_tiers":["fast"],"input_modalities":["text"],"context_window":1},
          {"slug":"unsupported","visibility":"list","supported_in_api":false,"priority":9,"supported_reasoning_levels":[],"additional_speed_tiers":[],"input_modalities":["text"],"context_window":1}
        ]}"#;
    let catalog = parse_codex_catalog(json).expect("catalog");
    assert_eq!(catalog.len(), 1);
    let model = &catalog[0];
    assert_eq!(model.id.as_str(), "gpt-5.4-mini");
    assert!(model.has_tool_use);
    assert!(model.has_reasoning);
    assert_eq!(model.reasoning_efforts.len(), 2);
    assert!(!model.supports_fast_mode);
    assert!(model.has_vision);
    assert!(model.has_file_input);
    assert_eq!(model.context_window, 272_000);
}

#[test]
fn codex_catalog_url_uses_the_resolved_compatibility_version() {
    let version = Version::parse("0.999.1").expect("version");
    let url = models_url(None, Some(&version)).expect("url");
    assert!(url.contains("client_version=0.999.1"));
    assert!(!url.contains("client_version=0.148.0"));
}

#[test]
fn host_managed_codex_catalog_auth_carries_no_local_headers() {
    let auth = catalog_request_auth(CatalogAccess::HostManaged).expect("host managed");
    assert!(auth.credential.is_none());
    assert!(auth.account_id.is_none());
}
