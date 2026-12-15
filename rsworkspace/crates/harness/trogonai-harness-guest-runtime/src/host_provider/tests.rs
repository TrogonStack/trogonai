use super::*;

#[test]
fn uncertain_host_delivery_cannot_trigger_another_turn() {
    let code = ProviderError::WIT_OUTCOME_UNKNOWN;
    let error = error_from_wit(wit::ProviderError::Malformed(code.into()));
    assert!(matches!(error, ProviderError::OutcomeUnknown(_)));
    assert!(!error.is_retryable());
    for message in [format!("{code} "), format!("diagnostic {code}"), String::new()] {
        let error = error_from_wit(wit::ProviderError::Malformed(message.clone()));
        assert!(matches!(error, ProviderError::Malformed(detail) if detail == message));
    }
}

fn described(model: &str, efforts: &[&str]) -> wit::ModelCapabilities {
    wit::ModelCapabilities {
        premium_latency: wit::PremiumLatencyCapability::Unknown,
        model: model.to_owned(),
        reasoning: true,
        reasoning_efforts: efforts.iter().map(|effort| (*effort).to_owned()).collect(),
        fast_mode: true,
        tool_use: true,
        vision: false,
        file_input: false,
        web_search: false,
        explicit_caching: false,
        implicit_caching: true,
        context_window: 200_000,
        max_output_tokens: 0,
    }
}

#[test]
fn the_host_catalog_keeps_efforts_and_fast_mode_and_drops_what_is_unreadable() {
    let entry = catalog_entry_from_wit(described("rust/test1", &["low", "", "high"])).expect("a readable model");

    assert_eq!(entry.id.as_str(), "rust/test1");
    let efforts: Vec<_> = entry.reasoning_efforts.iter().map(ToString::to_string).collect();
    assert_eq!(efforts, ["low", "high"]);
    assert!(entry.supports_fast_mode);
    assert!(entry.has_implicit_caching);
    assert_eq!(entry.context_window, 200_000);
    assert!(catalog_entry_from_wit(described("", &["low"])).is_none());
}

#[test]
fn web_search_support_follows_the_hosts_declared_flag_for_the_matching_model() {
    let mut capable = described("rust/test1", &["low"]);
    capable.web_search = true;
    let entries = vec![described("other/model", &["low"]), capable];
    let model = ModelId::new("rust/test1").expect("a model id");

    assert!(web_search_supported_by(&entries, &model));
}

#[test]
fn web_search_support_is_false_when_the_host_does_not_declare_it() {
    let entries = vec![described("rust/test1", &["low"])];
    let model = ModelId::new("rust/test1").expect("a model id");

    assert!(!web_search_supported_by(&entries, &model));
}

#[test]
fn web_search_support_is_false_for_an_unlisted_model() {
    let entries = vec![described("other/model", &["low"])];
    let model = ModelId::new("rust/test1").expect("a model id");

    assert!(!web_search_supported_by(&entries, &model));
}

#[test]
fn a_cancelled_host_catalog_read_stays_a_cancellation() {
    assert_eq!(
        catalog_failure(&wit::ProviderError::Cancelled).category,
        FailureCategory::Cancellation
    );
    let refused = catalog_failure(&wit::ProviderError::Upstream(wit::UpstreamError {
        status: 503,
        message: String::new(),
    }));
    assert_eq!(refused.category, FailureCategory::HttpStatus);
    assert_eq!(refused.http_status, Some(HttpStatus::new(503)));
}
#[test]
fn premium_host_catalog_capability_requires_the_matching_model_and_admitted_routing() {
    let model = ModelId::new("openai/gpt-6-astra").unwrap();
    let routing = trogonai_harness_types::ProviderRouting::gateway_default();
    assert_eq!(
        premium_capability_from_catalog(&[], &model, &routing),
        PremiumLatencyCapability::Unknown
    );
    let mut entry = described(model.as_str(), &[]);
    entry.premium_latency = wit::PremiumLatencyCapability::Ultrafast;
    let entries = [entry];
    assert_eq!(
        premium_capability_from_catalog(&entries, &model, &routing),
        PremiumLatencyCapability::Ultrafast
    );
    let restricted = trogonai_harness_types::ProviderRouting::new(
        trogonai_harness_types::ProviderOrder::from_slugs(["azure"]).unwrap(),
        true,
    );
    assert_eq!(
        premium_capability_from_catalog(&entries, &model, &restricted),
        PremiumLatencyCapability::Unsupported
    );
    let unlisted = ModelId::new("openai/gpt-6.1-sol").unwrap();
    assert_eq!(
        premium_capability_from_catalog(&entries, &unlisted, &routing),
        PremiumLatencyCapability::Unknown
    );
    let ineligible = ModelId::new("anthropic/model").unwrap();
    assert_eq!(
        premium_capability_from_catalog(&entries, &ineligible, &routing),
        PremiumLatencyCapability::Unsupported
    );
}

#[test]
fn host_catalog_preserves_premium_capability_without_enabling_a_preference() {
    let mut described = described("openai/gpt-6-astra", &[]);
    described.premium_latency = wit::PremiumLatencyCapability::Ultrafast;
    let entry = catalog_entry_from_wit(described).unwrap();
    assert_eq!(
        entry.premium_latency,
        trogonai_harness_types::service_tier::PremiumLatencyCapability::Ultrafast
    );
    assert_eq!(
        entry.gateway_metadata().features.premium_latency,
        trogonai_harness_types::service_tier::PremiumLatencyCapability::Ultrafast
    );
}

#[test]
fn managed_text_excludes_agent_defaults_and_refuses_history() {
    use trogonai_harness_contracts::provider::{RequestOptions, VerifiedImages};

    let request = || ProviderRequest {
        model: ModelId::new("openai/test").unwrap(),
        messages: vec![Message::system("local instructions"), Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions {
            retries: AttemptOwner::Agent,
            max_output_tokens: Some(32768),
            deadline: Some(Duration::from_secs(2)),
            ..Default::default()
        },
        images: VerifiedImages::none(),
    };
    let ordinary = BoundRequestProfile::parse(None).unwrap().project(request()).unwrap();
    assert_eq!(ordinary.messages.len(), 2);
    assert_eq!(ordinary.options.max_output_tokens, Some(32768));
    assert!(BoundRequestProfile::parse(Some(br#"{"providerRequestProfile":false}"#)).is_err());
    let profile = BoundRequestProfile::parse(Some(br#"{"providerRequestProfile":"managed-user-text-v1"}"#)).unwrap();
    assert!(profile.project(request()).is_err());
    assert!(profile.admit_prompt("", false).is_err());
    assert!(profile.admit_prompt("hello", true).is_err());
    profile.clone().admit_prompt("hello", false).unwrap();
    assert!(profile.admit_prompt("other", false).is_err());
    let text = profile.project(request()).unwrap();
    assert_eq!(text.messages, vec![Message::user("hello")]);
    assert_eq!(text.options.max_output_tokens, None);
    assert_eq!(text.options.deadline, Some(Duration::from_secs(2)));
    assert_eq!(text.options.retries, AttemptOwner::Agent);
    assert_eq!(text.tool_choice, ToolChoice::None);
    for mutation in 0..5 {
        let mut other = request();
        match mutation {
            0 => other.messages.push(Message::user("second")),
            1 => other.messages.push(Message::system("trailing")),
            2 => other.tool_choice = ToolChoice::Required,
            3 => other.options.vision = VisionMode::Required,
            _ => other.messages.clear(),
        }
        assert!(profile.project(other).is_err());
    }
}

#[test]
fn managed_text_preserves_the_submitted_utf8_boundary_before_local_notes() {
    use trogonai_harness_contracts::provider::{RequestOptions, VerifiedImages};

    let profile = BoundRequestProfile::parse(Some(br#"{"providerRequestProfile":"managed-user-text-v1"}"#)).unwrap();
    let original = "hello\n\n<context>literal</context>\n雪";
    profile.admit_prompt(original, false).unwrap();
    let project = |text: &str| {
        profile.project(ProviderRequest {
            model: ModelId::new("openai/test").unwrap(),
            messages: vec![Message::user(text)],
            tools: Vec::new(),
            selected_dynamic: Vec::new(),
            tool_choice: ToolChoice::Auto,
            options: RequestOptions::default(),
            images: VerifiedImages::none(),
        })
    };
    let projected = project(&format!("{original}\n\nlocal context")).unwrap();
    assert_eq!(projected.messages, vec![Message::user(original)]);
    assert!(project(&original.replace("hello", "other")).is_err());
    assert!(project(&format!("{original}more")).is_err());
    assert!(project(&original.replace('雪', "🌲")).is_err());
    assert!(project("short").is_err());
}
