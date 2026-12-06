use trogonai_harness_types::{Credential, CredentialSource};

use super::*;

#[test]
fn grok_title_model_matches_provider_policy() {
    assert_eq!(TITLE_MODEL, "grok-4.5");
}

#[test]
fn grok_catalog_parser_joins_provider_owned_subscription_capabilities_and_modalities() {
    let subscription_json = r#"{"data":[
          {"id":"current-a","model":"current-a","api_backend":"responses","context_window":500123,"max_completion_tokens":32768,"supports_reasoning_effort":true,"reasoning_efforts":[{"value":"xhigh"},{"value":"medium"}]},
          {"id":"current-b","model":"current-b","api_backend":"responses","context_window":480321,"supports_reasoning_effort":true,"reasoning_efforts":[{"value":"provider-next"},{"value":"low"}]},
          {"id":"chat-only","model":"chat-only","api_backend":"chat_completions","context_window":200000,"supports_reasoning_effort":false,"reasoning_efforts":[]}
        ]}"#;
    let modalities_json = r#"{"models":[
          {"id":"current-a","input_modalities":["text","image"],"output_modalities":["text"]},
          {"id":"current-b","input_modalities":["text"],"output_modalities":["text"]},
          {"id":"chat-only","input_modalities":["text"],"output_modalities":["text"]}
        ]}"#;
    let catalog = parse_grok_catalog(subscription_json, Some(modalities_json)).expect("catalog");
    assert_eq!(catalog.len(), 2);

    let first = &catalog[0];
    assert_eq!(first.id.as_str(), "current-a");
    assert_eq!(first.context_window, 500_123);
    assert_eq!(first.max_tokens, 32_768);
    assert_eq!(first.reasoning_efforts.len(), 2);
    assert_eq!(first.reasoning_efforts[0].label(), "xhigh");
    assert_eq!(first.reasoning_efforts[1].label(), "medium");
    assert!(first.has_vision);
    assert!(first.has_file_input);

    let second = &catalog[1];
    assert_eq!(second.id.as_str(), "current-b");
    assert_eq!(second.context_window, 480_321);
    assert_eq!(second.max_tokens, 0);
    assert_eq!(second.reasoning_efforts.len(), 2);
    assert_eq!(second.reasoning_efforts[0].label(), "provider-next");
    assert_eq!(second.reasoning_efforts[1].label(), "low");
    assert!(!second.has_vision);
}

#[test]
fn grok_catalog_rejects_missing_provider_owned_capability_metadata() {
    let modalities = r#"{"models":[{"id":"current","input_modalities":["text"],"output_modalities":["text"]}]}"#;
    let cases = [
        r#"{"data":[{"id":"current","model":"current","api_backend":"responses","supports_reasoning_effort":false,"reasoning_efforts":[]}]}"#,
        r#"{"data":[{"id":"current","model":"current","api_backend":"responses","context_window":500000,"supports_reasoning_effort":true,"reasoning_efforts":[]}]}"#,
    ];
    for subscription in cases {
        assert!(parse_grok_catalog(subscription, Some(modalities)).is_err());
    }
}

#[test]
fn a_model_the_modality_list_omits_keeps_subscription_capabilities() {
    let subscription_json = r#"{"data":[
          {"id":"described","model":"described","api_backend":"responses","context_window":500000,"supports_reasoning_effort":false,"reasoning_efforts":[]},
          {"id":"build-fast","model":"build-fast","api_backend":"responses","context_window":500000,"supports_reasoning_effort":false,"reasoning_efforts":[]}
        ]}"#;
    let modalities_json = r#"{"models":[
          {"id":"described","input_modalities":["text"],"output_modalities":["text"]}
        ]}"#;

    let catalog = parse_grok_catalog(subscription_json, Some(modalities_json))
        .expect("the described model survives the undescribed one");

    assert_eq!(
        catalog.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(),
        vec!["described", "build-fast"],
        "subscription inventory remains authoritative"
    );
    assert!(!catalog[1].has_vision);
    assert!(!catalog[1].has_file_input);
}

#[test]
fn a_catalog_without_optional_descriptions_keeps_subscription_inventory() {
    let subscription_json = r#"{"data":[
          {"id":"build-fast","model":"build-fast","api_backend":"responses","context_window":500000,"supports_reasoning_effort":false,"reasoning_efforts":[]}
        ]}"#;
    let modalities_json = r#"{"models":[
          {"id":"unrelated","input_modalities":["text"],"output_modalities":["text"]}
        ]}"#;

    let catalog = parse_grok_catalog(subscription_json, Some(modalities_json)).expect("a catalog");

    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].id.as_str(), "build-fast");
    assert!(!catalog[0].has_vision);
}

#[test]
fn grok_catalog_urls_use_provider_owned_subscription_and_modality_endpoints() {
    assert_eq!(subscription_models_url(None).expect("models"), DEFAULT_MODELS_ENDPOINT);
    assert_eq!(modalities_url(None).expect("modalities"), DEFAULT_MODALITIES_ENDPOINT);
}

#[test]
fn grok_subscription_catalog_requires_account_identity_before_network_io() {
    let token = Credential::new("grok-token").expect("token");
    let missing_account = CatalogAccess::Authenticated {
        source: CredentialSource::GrokSubscription,
        credential: &token,
        team_context: None,
        account_id: None,
        authority: trogonai_harness_auth::CatalogAuthority::Automatic,
    };
    assert!(catalog_request_auth(missing_account).is_none());

    let invalid_account = CatalogAccess::Authenticated {
        source: CredentialSource::GrokSubscription,
        credential: &token,
        team_context: None,
        account_id: Some("acct\r\ninjected"),
        authority: trogonai_harness_auth::CatalogAuthority::Automatic,
    };
    let auth = catalog_request_auth(invalid_account).expect("auth present");
    assert!(CredentialAccountId::parse(auth.account_id.expect("account")).is_err());
}

#[test]
fn grok_oversized_catalog_responses_are_terminal_malformed_data() {
    let failure = catalog_fetch_failure(CatalogBodyError::TooLarge);
    assert_eq!(failure.category, FailureCategory::MalformedResponse);
    assert!(!failure.retryable);
}

#[test]
fn grok_model_ids_enforce_the_exact_provider_local_bound() {
    let exact_json = build_catalog_json(1, MAX_MODEL_ID_BYTES, 0);
    let exact_modalities = build_modalities_json(MAX_MODEL_ID_BYTES);
    let exact = parse_grok_catalog(&exact_json, Some(&exact_modalities)).expect("exact");
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].id.as_str().len(), MAX_MODEL_ID_BYTES);

    let excess_json = build_catalog_json(1, MAX_MODEL_ID_BYTES + 1, 0);
    let excess_modalities = build_modalities_json(MAX_MODEL_ID_BYTES + 1);
    assert!(parse_grok_catalog(&excess_json, Some(&excess_modalities)).is_err());
}

#[test]
fn host_managed_grok_catalog_auth_carries_no_local_headers() {
    let auth = catalog_request_auth(CatalogAccess::HostManaged).expect("host managed");
    assert!(auth.credential.is_none());
    assert!(auth.account_id.is_none());
    assert!(!auth.include_subscription_headers);
}

fn build_catalog_json(model_count: usize, id_bytes: usize, total_bytes: usize) -> String {
    let mut out = String::from("{\"data\":[");
    for index in 0..model_count {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":\"");
        out.push_str(&"g".repeat(id_bytes));
        out.push_str("\",\"model\":\"");
        out.push_str(&"g".repeat(id_bytes));
        out.push_str("\",\"api_backend\":\"responses\",\"context_window\":1000,\"supports_reasoning_effort\":false,\"reasoning_efforts\":[]}");
    }
    if total_bytes > 0 {
        out.push_str("],\"padding\":\"");
        let suffix = "\"}";
        let padding = total_bytes.saturating_sub(out.len() + suffix.len());
        out.push_str(&"p".repeat(padding));
        out.push_str(suffix);
    } else {
        out.push_str("]}");
    }
    out
}

fn build_modalities_json(id_bytes: usize) -> String {
    format!(
        "{{\"models\":[{{\"id\":\"{id}\",\"input_modalities\":[\"text\"],\"output_modalities\":[\"text\"]}}]}}",
        id = "g".repeat(id_bytes)
    )
}
