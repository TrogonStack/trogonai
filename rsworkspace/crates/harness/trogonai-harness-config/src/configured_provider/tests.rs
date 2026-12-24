use serde_json::Map;
use trogonai_harness_types::provider::ProviderId;

use super::*;

const TEST_JSON: &str = r#"{"local":{"protocol":"openai-chat-completions","base_url":"http://localhost:11434/v1/","auth":{"type":"none"}},
"router":{"protocol":"openai-chat-completions","base_url":"https://openrouter.ai/api/v1","auth":{"type":"bearer","env":"OPENROUTER_API_KEY"},"tool_choice_mode":"send","reviewer_model":"openai/review","model_metadata":{"openai/gpt-4.1":{"context_window":8192,"max_output_tokens":1024,"supports_tool_use":true,"supports_vision":false},"unknown":{}}}}"#;

const TEST_REQUIRED_FIELDS: &str =
    r#""protocol":"openai-chat-completions","base_url":"https://example.com/v1","auth":{"type":"none"}"#;

fn local_provider_json(extra_fields: &str) -> String {
    format!(r#"{{"local":{{{TEST_REQUIRED_FIELDS},{extra_fields}}}}}"#)
}

#[test]
fn registry_exposes_binding_identities_for_provider_bind() {
    let registry = Registry::parse_json(TEST_JSON).expect("valid providers");
    let local = ProviderId::parse("local").expect("local provider id");
    let bound = local.bind(&registry).expect("registry defines local");
    assert!(bound.same_authority(local.bind(&registry).expect("rebind stays stable")));
}

#[test]
fn configured_provider_owns_definitions_and_preserves_unknown_metadata() {
    let registry = Registry::parse_json(TEST_JSON).expect("valid providers");
    assert_eq!(registry.definitions.len(), 2);
    let local = registry.get("local").expect("local provider");
    assert_eq!(local.auth, Auth::None);
    assert_eq!(
        local.protocol,
        Protocol::OpenaiChatCompletions {
            system_messages: SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Omit,
            fallback_models: Vec::new(),
            list_models: false,
        }
    );
    assert!(local.reviewer_model.is_none());
    assert_eq!(local.request_url(), "http://localhost:11434/v1/chat/completions");
    let router = registry.get("router").expect("router provider");
    assert_eq!(router.auth, Auth::Bearer("OPENROUTER_API_KEY".to_owned()));
    assert_eq!(router.reviewer_model.as_deref(), Some("openai/review"));
    assert_eq!(
        router.protocol,
        Protocol::OpenaiChatCompletions {
            system_messages: SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Send,
            fallback_models: Vec::new(),
            list_models: false,
        }
    );
    let metadata = router.model("openai/gpt-4.1").expect("known model");
    assert_eq!(metadata.context_window, Some(8192));
    assert_eq!(metadata.max_output_tokens, Some(1024));
    assert_eq!(metadata.supports_tool_use, Some(true));
    assert_eq!(metadata.supports_vision, Some(false));
    let unknown = router.model("unknown").expect("unknown model row");
    assert!(unknown.context_window.is_none());
    assert!(unknown.max_output_tokens.is_none());
    assert!(unknown.supports_tool_use.is_none());
    assert!(unknown.supports_vision.is_none());
    assert!(router.model("missing").is_none());
    assert!(registry.get("Router").is_none());
}

#[test]
fn configured_provider_url_policy_and_prefix_normalization() {
    let valid = [
        ("https://example.com", "https://example.com"),
        ("https://example.com/", "https://example.com"),
        ("https://example.com/api/v1/", "https://example.com/api/v1"),
        ("https://example.com/a//b/%2f/", "https://example.com/a//b/%2f"),
        ("http://localhost", "http://localhost"),
        ("http://127.0.0.1:80/v1", "http://127.0.0.1:80/v1"),
        ("http://[::1]:65535/v1", "http://[::1]:65535/v1"),
        ("HTTPS://Example.com/API/V1", "HTTPS://Example.com/API/V1"),
        ("https://[2001:db8::1]/v1", "https://[2001:db8::1]/v1"),
    ];
    for (input, expected) in valid {
        assert_eq!(validate_url(input).expect("valid url"), expected);
    }
    for url in [
        "",
        "https:/example.com",
        "https://",
        "https://user:secret@example.com",
        "https://@example.com",
        "https://example.com?",
        "https://example.com#",
        "https://example.com/\r\nx",
        "https://example.com/a b",
        "https://example.com\\evil",
        "https://example.com/%0a",
        "https://example.com/%7f",
        "https://example.com/%",
        "https://example.com/%zz",
        "https://example.com:",
        "https://example.com:+80",
        "https://example.com:-1",
        "https://example.com:8_0",
        "https://example.com:65536",
        "https://example.com:0",
        "https://example.com:abc",
        "https://[::1]extra",
        "https://[::1]extra:80",
        "https://[not-ip]:80",
        "https://::1",
        "https://%6cocalhost",
        "https://bad..host",
        "https://-bad.host",
        "https://bad_host",
    ] {
        assert_eq!(validate_url(url), Err(ParseError::InvalidBaseUrl), "{url}");
    }
    for url in [
        "http://example.com",
        "ftp://example.com",
        "http://127.0.0.2",
        "http://127.1",
        "http://2130706433",
        "http://localhost.evil",
        "http://[::ffff:127.0.0.1]",
        "http://[0:0:0:0:0:0:0:1]",
    ] {
        assert_eq!(validate_url(url), Err(ParseError::InsecureBaseUrl), "{url}");
    }
}

#[test]
fn configured_provider_binding_identity_separates_name_endpoint_and_auth_slot() {
    let registry = Registry::parse_json(TEST_JSON).expect("valid providers");
    let original = registry.get("router").expect("router").clone();
    let identity = original.binding_identity();
    assert_eq!(identity, original.binding_identity());
    let mut changed = original.clone();
    changed.id = "other".to_owned();
    assert_ne!(identity, changed.binding_identity());
    changed = original.clone();
    changed.base_url = "https://example.com/api/v1".to_owned();
    assert_ne!(identity, changed.binding_identity());
    changed = original.clone();
    changed.auth = Auth::Bearer("OTHER_KEY".to_owned());
    assert_ne!(identity, changed.binding_identity());
    changed.auth = Auth::None;
    assert_ne!(identity, changed.binding_identity());
    changed = original.clone();
    changed.base_url = validate_url("https://openrouter.ai/api/v1/").expect("normalized");
    assert_eq!(identity, changed.binding_identity());
}

fn hex(bytes: [u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// Saved sessions and provider replay carry this hash. A refactor that
// moved it would silently orphan them, so the bytes are pinned here.
#[test]
fn configured_provider_binding_identity_bytes_are_stable_for_saved_bindings() {
    let registry = Registry::parse_json(TEST_JSON).expect("valid providers");
    assert_eq!(
        hex(registry.get("router").expect("router").binding_identity()),
        "098378e182587745819405fc31c5ed4c8e3311a68fa0fac8a4236e574e4ebe3f"
    );
    assert_eq!(
        hex(registry.get("local").expect("local").binding_identity()),
        "baf7b71f94cb8f788e5276959f193d66c24926a6b4cdda179b27a3bceed3f971"
    );
}

const ANTHROPIC_REQUIRED_FIELDS: &str = r#""protocol":"anthropic-messages","base_url":"https://api.anthropic.com/v1","auth":{"type":"x-api-key","env":"ANTHROPIC_API_KEY"}"#;

fn anthropic_provider_json(extra_fields: &str) -> String {
    format!(r#"{{"claude":{{{ANTHROPIC_REQUIRED_FIELDS}{extra_fields}}}}}"#)
}

#[test]
fn fallback_models_reach_the_provider_spec_in_the_order_declared() {
    let registry = Registry::parse_json(&local_provider_json(
        r#""fallback_models":["qwen/qwen3-coder:free","openrouter/free"]"#,
    ))
    .expect("valid provider");
    let local = registry.get("local").expect("local");
    let expected = vec![
        ModelId::new("qwen/qwen3-coder:free").expect("model"),
        ModelId::new("openrouter/free").expect("model"),
    ];
    assert_eq!(
        local.protocol,
        Protocol::OpenaiChatCompletions {
            system_messages: SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Omit,
            fallback_models: expected.clone(),
            list_models: false,
        }
    );
    assert_eq!(
        local.provider_spec().protocol,
        trogonai_harness_gateway::ConfiguredProtocol::OpenaiChatCompletions {
            system_messages: trogonai_harness_gateway::chat_completions_protocol::SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: trogonai_harness_gateway::chat_completions_protocol::ToolChoiceMode::Omit,
            fallback_models: expected,
            list_models: false,
        }
    );
}

#[test]
fn fallback_models_do_not_change_the_binding_identity() {
    let plain = Registry::parse_json(&local_provider_json(r#""tool_choice_mode":"omit""#)).expect("valid provider");
    let with_fallbacks =
        Registry::parse_json(&local_provider_json(r#""fallback_models":["openrouter/free"]"#)).expect("valid provider");
    assert_eq!(
        plain.get("local").expect("local").binding_identity(),
        with_fallbacks.get("local").expect("local").binding_identity(),
        "a saved session stays bound to its provider when only the fallback chain changes"
    );
}

#[test]
fn fallback_models_that_are_not_a_list_of_distinct_ids_are_refused() {
    let too_many = format!(
        r#""fallback_models":[{}]"#,
        (0..=MAX_FALLBACK_MODELS)
            .map(|index| format!(r#""model-{index}""#))
            .collect::<Vec<_>>()
            .join(",")
    );
    for (fields, expected) in [
        (r#""fallback_models":[]"#.to_owned(), ParseError::InvalidFallbackModels),
        (
            r#""fallback_models":"openrouter/free""#.to_owned(),
            ParseError::InvalidFallbackModels,
        ),
        (r#""fallback_models":[1]"#.to_owned(), ParseError::InvalidFallbackModels),
        (
            r#""fallback_models":["a","a"]"#.to_owned(),
            ParseError::InvalidFallbackModels,
        ),
        (r#""fallback_models":[" a"]"#.to_owned(), ParseError::InvalidModelId),
        (too_many, ParseError::LimitExceeded),
    ] {
        assert_eq!(
            Registry::parse_json(&local_provider_json(&fields)),
            Err(expected),
            "{fields}"
        );
    }
}

#[test]
fn a_request_interval_reaches_the_provider_spec_on_either_protocol() {
    for (id, json) in [
        ("local", local_provider_json(r#""min_request_interval_ms":3500"#)),
        ("claude", anthropic_provider_json(r#","min_request_interval_ms":3500"#)),
    ] {
        let registry = Registry::parse_json(&json).expect("valid provider");
        let definition = registry.get(id).expect("declared provider");
        assert_eq!(
            definition.provider_spec().min_request_interval,
            Some(Duration::from_millis(3500)),
            "{json}"
        );
    }
}

#[test]
fn a_provider_without_a_request_interval_is_not_paced() {
    let registry = Registry::parse_json(&local_provider_json(r#""tool_choice_mode":"omit""#)).expect("valid provider");
    assert_eq!(
        registry
            .get("local")
            .expect("local")
            .provider_spec()
            .min_request_interval,
        None
    );
}

#[test]
fn an_unknown_outcome_policy_reaches_the_provider_spec_on_every_protocol() {
    for protocol in ["openai-chat-completions", "anthropic-messages", "openai-responses"] {
        for (setting, expected) in [
            ("", UnknownOutcome::Retry),
            (r#","unknown_outcome":"retry""#, UnknownOutcome::Retry),
            (r#","unknown_outcome":"stop""#, UnknownOutcome::Stop),
        ] {
            let json = format!(
                r#"{{"metered":{{"protocol":"{protocol}","base_url":"http://127.0.0.1:4010/v1","auth":{{"type":"none"}}{setting}}}}}"#
            );
            let registry = Registry::parse_json(&json).expect("valid provider");
            let definition = registry.get("metered").expect("declared provider");
            assert_eq!(definition.provider_spec().unknown_outcome, expected, "{json}");
        }
    }
}

#[test]
fn an_unknown_outcome_policy_outside_its_two_words_is_refused() {
    for value in [r#""ask""#, r#""Stop""#, "true", "null"] {
        assert_eq!(
            Registry::parse_json(&local_provider_json(&format!(r#""unknown_outcome":{value}"#))),
            Err(ParseError::InvalidUnknownOutcome),
            "{value}"
        );
    }
}

#[test]
fn a_request_interval_that_is_not_a_positive_whole_number_of_milliseconds_is_refused() {
    for (value, expected) in [
        ("0", ParseError::InvalidRequestInterval),
        ("-5", ParseError::InvalidRequestInterval),
        ("1.5", ParseError::InvalidRequestInterval),
        (r#""3000""#, ParseError::InvalidRequestInterval),
        ("null", ParseError::InvalidRequestInterval),
        ("600001", ParseError::LimitExceeded),
    ] {
        assert_eq!(
            Registry::parse_json(&local_provider_json(&format!(r#""min_request_interval_ms":{value}"#))),
            Err(expected),
            "{value}"
        );
    }
    assert!(
        Registry::parse_json(&local_provider_json(r#""min_request_interval_ms":600000"#)).is_ok(),
        "ten minutes is the longest interval accepted"
    );
}

#[test]
fn a_request_interval_does_not_change_the_binding_identity() {
    let plain = Registry::parse_json(&local_provider_json(r#""tool_choice_mode":"omit""#)).expect("valid provider");
    let paced =
        Registry::parse_json(&local_provider_json(r#""min_request_interval_ms":3000"#)).expect("valid provider");
    assert_eq!(
        plain.get("local").expect("local").binding_identity(),
        paced.get("local").expect("local").binding_identity()
    );
}

#[test]
fn system_messages_default_to_separate() {
    let registry = Registry::parse_json(&local_provider_json(r#""tool_choice_mode":"omit""#)).expect("valid provider");
    assert!(matches!(
        registry.get("local").expect("local").protocol,
        Protocol::OpenaiChatCompletions {
            system_messages: SystemMessages::Separate,
            ..
        }
    ));
}

#[test]
fn single_system_messages_reach_the_request_body() {
    let registry = Registry::parse_json(&local_provider_json(r#""system_messages":"single""#)).expect("valid provider");
    let local = registry.get("local").expect("local");
    assert!(matches!(
        local.protocol,
        Protocol::OpenaiChatCompletions {
            system_messages: SystemMessages::Single,
            ..
        }
    ));
    let request = trogonai_harness_contracts::provider::RequestData {
        model: ModelId::new("opaque/local-model:8b").expect("model"),
        instructions: vec![
            trogonai_harness_types::chat::Message::system("first"),
            trogonai_harness_types::chat::Message::system("second"),
        ],
        messages: vec![trogonai_harness_types::chat::Message::user("hi")],
        tools: trogonai_harness_contracts::provider::ToolSelection::default(),
        tool_choice: trogonai_harness_contracts::provider::ToolChoice::Auto,
        options: trogonai_harness_contracts::provider::RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    };
    let body: Value = serde_json::from_str(
        &trogonai_harness_gateway::build_request_with_spec(
            &local.provider_spec(),
            trogonai_harness_gateway::ToolChoiceMode::Omit,
            trogonai_harness_types::provider::ProviderId::parse("local").expect("id"),
            &request,
        )
        .expect("body"),
    )
    .expect("json");
    assert_eq!(
        body["messages"],
        serde_json::json!([
            {"role": "system", "content": "first\n\nsecond"},
            {"role": "user", "content": "hi"},
        ])
    );
}

#[test]
fn system_messages_other_than_separate_or_single_are_refused() {
    for value in [r#""merged""#, r#""Single""#, "true", "1"] {
        assert_eq!(
            Registry::parse_json(&local_provider_json(&format!(r#""system_messages":{value}"#))),
            Err(ParseError::InvalidSystemMessages),
            "{value}"
        );
    }
}

#[test]
fn system_messages_do_not_change_the_binding_identity() {
    let separate =
        Registry::parse_json(&local_provider_json(r#""system_messages":"separate""#)).expect("valid provider");
    let single = Registry::parse_json(&local_provider_json(r#""system_messages":"single""#)).expect("valid provider");
    assert_eq!(
        separate.get("local").expect("local").binding_identity(),
        single.get("local").expect("local").binding_identity(),
        "a saved session stays bound to its provider when only the system message layout changes"
    );
}

#[test]
fn a_reasoning_effort_reaches_the_provider_spec() {
    let registry = Registry::parse_json(&local_provider_json(r#""reasoning_effort":"none""#)).expect("valid provider");
    let local = registry.get("local").expect("local");
    let none = EffortName::new("none").expect("effort");
    assert!(matches!(
        &local.protocol,
        Protocol::OpenaiChatCompletions { reasoning_effort: Some(effort), .. } if *effort == none
    ));
    assert!(matches!(
        local.provider_spec().protocol,
        trogonai_harness_gateway::ConfiguredProtocol::OpenaiChatCompletions {
            reasoning_effort: Some(effort),
            ..
        } if effort == none
    ));
}

#[test]
fn no_reasoning_effort_is_configured_by_default() {
    let registry = Registry::parse_json(&local_provider_json(r#""tool_choice_mode":"omit""#)).expect("valid provider");
    assert!(matches!(
        registry.get("local").expect("local").protocol,
        Protocol::OpenaiChatCompletions {
            reasoning_effort: None,
            ..
        }
    ));
}

#[test]
fn a_reasoning_effort_that_is_not_an_effort_word_is_refused() {
    for value in [r#""""#, r#""high please""#, r#""a\"b""#, "1", "null"] {
        assert_eq!(
            Registry::parse_json(&local_provider_json(&format!(r#""reasoning_effort":{value}"#))),
            Err(ParseError::InvalidReasoningEffort),
            "{value}"
        );
    }
}

#[test]
fn a_reasoning_effort_does_not_change_the_binding_identity() {
    let plain = Registry::parse_json(&local_provider_json(r#""tool_choice_mode":"omit""#)).expect("valid provider");
    let effort = Registry::parse_json(&local_provider_json(r#""reasoning_effort":"none""#)).expect("valid provider");
    assert_eq!(
        plain.get("local").expect("local").binding_identity(),
        effort.get("local").expect("local").binding_identity(),
    );
}

#[test]
fn a_reasoning_effort_is_unknown_on_an_anthropic_provider() {
    assert_eq!(
        Registry::parse_json(&anthropic_provider_json(r#","reasoning_effort":"none""#)),
        Err(ParseError::UnknownField)
    );
}

#[test]
fn system_messages_are_unknown_on_an_anthropic_provider() {
    assert_eq!(
        Registry::parse_json(&anthropic_provider_json(r#","system_messages":"single""#)),
        Err(ParseError::UnknownField)
    );
}

#[test]
fn fallback_models_are_unknown_on_an_anthropic_provider() {
    assert_eq!(
        Registry::parse_json(&anthropic_provider_json(r#","fallback_models":["claude-haiku-5-5"]"#)),
        Err(ParseError::UnknownField)
    );
}

#[test]
fn an_anthropic_provider_defaults_to_the_current_version_and_dropped_thinking() {
    let registry = Registry::parse_json(&anthropic_provider_json("")).expect("valid provider");
    let claude = registry.get("claude").expect("claude");

    assert_eq!(
        claude.protocol,
        Protocol::AnthropicMessages {
            anthropic_version: AnthropicVersion::new("2026-10-21").expect("version"),
            thinking_binding: ThinkingBinding::DropMismatched,
            cache_ttl: CacheTtl::FiveMinutes,
        }
    );
    assert_eq!(claude.auth, Auth::ApiKeyHeader("ANTHROPIC_API_KEY".to_owned()));
    assert_eq!(claude.request_url(), "https://api.anthropic.com/v1/messages");
    assert_eq!(
        registry.credential_slot("claude"),
        Some(ConfiguredCredentialSlot::ApiKeyHeader {
            env_var: "ANTHROPIC_API_KEY".to_owned()
        })
    );
}

#[test]
fn an_anthropic_provider_takes_its_own_version_binding_and_model_settings() {
    let json = anthropic_provider_json(
        r#","anthropic_version":"2023-06-01","thinking_binding":"off","cache_ttl":"1h","model_metadata":{"claude-opus-5-5":{"reasoning_efforts":["low","high"],"thinking":"omitted","refusal_fallback":"default"}}"#,
    );
    let registry = Registry::parse_json(&json).expect("valid provider");
    let claude = registry.get("claude").expect("claude");

    assert_eq!(
        claude.protocol,
        Protocol::AnthropicMessages {
            anthropic_version: AnthropicVersion::new("2023-06-01").expect("version"),
            thinking_binding: ThinkingBinding::Unmanaged,
            cache_ttl: CacheTtl::OneHour,
        }
    );
    let model = claude.model("claude-opus-5-5").expect("model row");
    assert_eq!(
        model.reasoning_efforts,
        [
            EffortName::new("low").expect("effort"),
            EffortName::new("high").expect("effort")
        ]
    );
    assert_eq!(model.thinking, ThinkingMode::Omitted);
    assert_eq!(model.refusal_fallback, RefusalFallback::ServerDefault);
    assert_eq!(
        claude.provider_spec().model_metadata[0].refusal_fallback,
        RefusalFallback::ServerDefault
    );
}

#[test]
fn the_anthropic_provider_exists_without_being_declared() {
    let registry = Registry::default();
    let builtin = registry.get("anthropic").expect("the built-in provider");

    assert_eq!(builtin.request_url(), "https://api.anthropic.com/v1/messages");
    assert_eq!(builtin.auth, Auth::ApiKeyHeader("ANTHROPIC_API_KEY".to_owned()));
    assert_eq!(builtin.default_model.as_deref(), Some("claude-opus-5-5"));
    assert!(builtin.model("claude-opus-5-5").is_some());
    // Nobody using the built-in provider has agreed to be answered by
    // another model.
    assert!(
        builtin
            .model_metadata
            .iter()
            .all(|model| model.refusal_fallback == RefusalFallback::Off)
    );
    assert!(registry.binding_identity("anthropic").is_some());
    assert_eq!(
        registry
            .all()
            .map(|definition| definition.id.as_str())
            .collect::<Vec<_>>(),
        ["anthropic", "openrouter", "opencode", "opencode-go"]
    );
    // It is not a declaration, so nothing that writes settings sees it.
    assert!(registry.definitions.is_empty());
}

fn described(id: &str, context_window: u32) -> trogonai_harness_gateway::ConfiguredModelMetadata {
    trogonai_harness_gateway::ConfiguredModelMetadata {
        id: id.to_owned(),
        context_window: Some(context_window),
        max_output_tokens: Some(20_000),
        supports_tool_use: Some(true),
        supports_vision: Some(true),
        display_name: Some("Described".to_owned()),
        reasoning_efforts: vec!["high".to_owned(), "not an effort".to_owned()],
        thinking: ThinkingMode::Adaptive,
        refusal_fallback: trogonai_harness_gateway::RefusalFallback::Off,
    }
}

#[test]
fn a_description_from_the_provider_fills_a_gap_in_the_built_in_definition() {
    let mut registry = Registry::default();
    let binding = registry.binding_identity("anthropic");

    registry.describe_model("anthropic", &described("claude-next-1", 300_000));

    let provider = registry.get("anthropic").expect("the provider");
    let row = provider.model("claude-next-1").expect("the described model");
    assert_eq!(row.context_window, Some(300_000));
    assert_eq!(row.max_output_tokens, Some(20_000));
    assert_eq!(row.display_name.as_deref(), Some("Described"));
    // A built-in model already has a name, and keeps it.
    registry.describe_model("anthropic", &described("claude-opus-5-5", 1));
    assert_eq!(
        registry
            .get("anthropic")
            .expect("the provider")
            .model("claude-opus-5-5")
            .expect("built in")
            .display_name
            .as_deref(),
        Some("Claude Opus 5.5")
    );
    let provider = registry.get("anthropic").expect("the provider");
    let row = provider.model("claude-next-1").expect("the described model");
    assert_eq!(row.reasoning_efforts, [EffortName::new("high").expect("effort")]);
    // The rows the definition came with are still there.
    assert!(provider.model("claude-opus-5-5").is_some());
    assert_eq!(provider.default_model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(
        registry.binding_identity("anthropic"),
        binding,
        "a session saved against the provider must still resume on it"
    );
    assert_eq!(
        ids(&registry),
        ["anthropic", "opencode", "opencode-go", "openrouter"],
        "describing a model holds a copy of the built-in, it does not add a second"
    );
}

#[test]
fn a_description_from_the_provider_never_replaces_what_the_definition_says() {
    let json = anthropic_provider_json(r#","model_metadata":{"claude-opus-5-5":{"context_window":123456}}"#);
    let mut registry = Registry::parse_json(&json).expect("valid provider");

    registry.describe_model("claude", &described("claude-opus-5-5", 999_999));
    registry.describe_model("claude", &described("claude-next-1", 300_000));
    registry.describe_model("nowhere", &described("claude-next-1", 300_000));

    let provider = registry.get("claude").expect("the provider");
    assert_eq!(
        provider.model("claude-opus-5-5").expect("declared").context_window,
        Some(123_456)
    );
    assert_eq!(
        provider.model("claude-next-1").expect("described").context_window,
        Some(300_000)
    );
    // The one thing the provider adds to a declared row is a name.
    assert_eq!(
        provider
            .model("claude-opus-5-5")
            .expect("declared")
            .display_name
            .as_deref(),
        Some("Described")
    );
    assert_eq!(registry.definitions.len(), 1);
}

#[test]
fn declaring_the_anthropic_id_replaces_the_built_in_provider() {
    let json = r#"{"anthropic":{"protocol":"anthropic-messages","base_url":"https://llm.example.com/v1","auth":{"type":"bearer","env":"PROXY_TOKEN"}}}"#;
    let registry = Registry::parse_json(json).expect("valid provider");
    let declared = registry.get("anthropic").expect("the declared provider");

    assert_eq!(declared.base_url, "https://llm.example.com/v1");
    assert_eq!(declared.default_model, None);
    assert_ne!(
        registry.binding_identity("anthropic"),
        Registry::default().binding_identity("anthropic"),
        "a session saved against one must not resume on the other"
    );
    assert_eq!(
        ids(&registry),
        ["anthropic", "opencode", "opencode-go", "openrouter"],
        "the declaration replaces the built-in rather than standing beside it"
    );
}

fn ids(registry: &Registry) -> Vec<&str> {
    let mut ids: Vec<_> = registry.all().map(|definition| definition.id.as_str()).collect();
    ids.sort_unstable();
    ids
}

#[test]
fn the_opencode_providers_exist_without_being_declared() {
    let registry = Registry::default();
    for (id, url) in [
        ("opencode", "https://opencode.ai/inference/openai/v1/chat/completions"),
        (
            "opencode-go",
            "https://opencode.ai/inference/go/openai/v1/chat/completions",
        ),
    ] {
        let builtin = registry.get(id).expect("the built-in provider");
        assert_eq!(builtin.request_url(), url);
        assert_eq!(builtin.auth, Auth::Bearer("OPENCODE_API_KEY".to_owned()));
        // Free models answer only OpenCode's own client, and a paid
        // default would bill someone who never chose it.
        assert_eq!(builtin.default_model, None, "{id}");
        assert!(builtin.model_metadata.is_empty());
        assert_eq!(
            builtin.protocol,
            Protocol::OpenaiChatCompletions {
                system_messages: SystemMessages::Separate,
                reasoning_effort: None,
                tool_choice_mode: ToolChoiceMode::Omit,
                fallback_models: Vec::new(),
                list_models: true,
            }
        );
        assert_eq!(
            builtin.session_header.as_ref().map(SessionHeader::as_str),
            Some("x-opencode-session")
        );
        assert!(registry.binding_identity(id).is_some());
    }
}

#[test]
fn only_the_go_subscription_reports_plan_limits() {
    let registry = Registry::default();
    let go = registry.get("opencode-go").expect("the built-in provider");
    assert_eq!(go.plan_usage, Some(PlanUsage::Opencode));
    assert_eq!(
        go.plan_usage_url().as_deref(),
        Some("https://opencode.ai/inference/go/v1/usage")
    );
    let pay_as_you_go = registry.get("opencode").expect("the built-in provider");
    assert_eq!(pay_as_you_go.plan_usage_url(), None);
    assert_eq!(registry.get("openrouter").and_then(Definition::plan_usage_url), None);
}

#[test]
fn a_declared_plan_usage_reads_beside_its_base_url() {
    let json = r#"{"router":{"protocol":"openai-chat-completions","base_url":"http://127.0.0.1:4010/v1","auth":{"type":"bearer","env":"ROUTER_TOKEN"},"plan_usage":"opencode"}}"#;
    let registry = Registry::parse_json(json).expect("valid provider");
    assert_eq!(
        registry.get("router").and_then(Definition::plan_usage_url).as_deref(),
        Some("http://127.0.0.1:4010/v1/usage")
    );
}

#[test]
fn plan_usage_is_accepted_only_on_chat_completions_and_only_in_a_known_format() {
    for (json, expected) in [
        (
            r#"{"claude":{"protocol":"anthropic-messages","base_url":"https://api.anthropic.com/v1","auth":{"type":"none"},"plan_usage":"opencode"}}"#,
            ParseError::UnknownField,
        ),
        (
            r#"{"router":{"protocol":"openai-chat-completions","base_url":"https://router.example.com/v1","auth":{"type":"none"},"plan_usage":"codex"}}"#,
            ParseError::InvalidPlanUsage,
        ),
        (
            r#"{"router":{"protocol":"openai-chat-completions","base_url":"https://router.example.com/v1","auth":{"type":"none"},"plan_usage":true}}"#,
            ParseError::InvalidPlanUsage,
        ),
    ] {
        assert_eq!(Registry::parse_json(json), Err(expected), "{json}");
    }
}

#[test]
fn the_openrouter_provider_exists_without_being_declared() {
    let registry = Registry::default();
    let builtin = registry.get("openrouter").expect("the built-in provider");

    assert_eq!(builtin.request_url(), "https://openrouter.ai/api/v1/chat/completions");
    assert_eq!(builtin.auth, Auth::Bearer("OPENROUTER_API_KEY".to_owned()));
    assert_eq!(builtin.default_model.as_deref(), Some("openrouter/free"));
    assert_eq!(
        builtin.protocol,
        Protocol::OpenaiChatCompletions {
            system_messages: SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Omit,
            fallback_models: Vec::new(),
            list_models: false,
        },
        "a paid model is never silently answered by a free one"
    );
    let free = builtin.model("openrouter/free").expect("the free router row");
    assert_eq!(free.supports_tool_use, Some(true));
    assert!(free.reasoning_efforts.is_empty());
    assert_eq!(builtin.min_request_interval, None);
    assert!(registry.binding_identity("openrouter").is_some());
}

#[test]
fn declaring_the_openrouter_id_replaces_the_built_in_provider() {
    let json = r#"{"openrouter":{"protocol":"openai-chat-completions","base_url":"https://proxy.example.com/v1","auth":{"type":"bearer","env":"PROXY_TOKEN"},"fallback_models":["openrouter/free"]}}"#;
    let registry = Registry::parse_json(json).expect("valid provider");
    let declared = registry.get("openrouter").expect("the declared provider");

    assert_eq!(declared.base_url, "https://proxy.example.com/v1");
    assert_eq!(declared.default_model, None);
    assert_ne!(
        registry.binding_identity("openrouter"),
        Registry::default().binding_identity("openrouter")
    );
    assert_eq!(ids(&registry), ["anthropic", "opencode", "opencode-go", "openrouter"]);
}

#[test]
fn a_provider_may_name_the_header_its_turns_carry_the_conversation_in() {
    for protocol in ["openai-chat-completions", "anthropic-messages"] {
        let json = format!(
            r#"{{"router":{{"protocol":"{protocol}","base_url":"https://router.example.com/v1","auth":{{"type":"bearer","env":"ROUTER_TOKEN"}},"session_header":"x-opencode-session"}}}}"#
        );
        let registry = Registry::parse_json(&json).expect("valid provider");
        let definition = registry.get("router").expect("declared");
        assert_eq!(
            definition.session_header.as_ref().map(SessionHeader::as_str),
            Some("x-opencode-session"),
            "{protocol}"
        );
        assert_eq!(
            definition
                .provider_spec()
                .session_header
                .as_ref()
                .map(SessionHeader::as_str),
            Some("x-opencode-session")
        );
    }
}

#[test]
fn a_session_header_that_would_replace_the_credential_is_refused() {
    for (header, expected) in [
        ("\"authorization\"", ParseError::OwnedSessionHeader),
        ("\"x-api-key\"", ParseError::OwnedSessionHeader),
        ("\"anthropic-version\"", ParseError::OwnedSessionHeader),
        ("\"X-Session\"", ParseError::InvalidSessionHeader),
        ("\"\"", ParseError::InvalidSessionHeader),
        ("true", ParseError::InvalidSessionHeader),
    ] {
        let json = format!(
            r#"{{"router":{{"protocol":"openai-chat-completions","base_url":"https://router.example.com/v1","auth":{{"type":"none"}},"session_header":{header}}}}}"#
        );
        assert_eq!(Registry::parse_json(&json), Err(expected), "{header}");
    }
}

#[test]
fn a_session_header_does_not_change_which_binding_a_saved_session_holds() {
    let plain = r#"{"router":{"protocol":"openai-chat-completions","base_url":"https://router.example.com/v1","auth":{"type":"none"}}}"#;
    let named = r#"{"router":{"protocol":"openai-chat-completions","base_url":"https://router.example.com/v1","auth":{"type":"none"},"session_header":"x-opencode-session"}}"#;
    assert_eq!(
        Registry::parse_json(plain).expect("valid").binding_identity("router"),
        Registry::parse_json(named).expect("valid").binding_identity("router")
    );
}

#[test]
fn a_setting_of_the_other_protocol_is_refused_like_any_unknown_field() {
    for (json, expected) in [
            (
                anthropic_provider_json(r#","tool_choice_mode":"send""#),
                ParseError::UnknownField,
            ),
            (
                local_provider_json(r#""anthropic_version":"2026-10-21""#),
                ParseError::UnknownField,
            ),
            (
                local_provider_json(r#""thinking_binding":"off""#),
                ParseError::UnknownField,
            ),
            (
                local_provider_json(r#""model_metadata":{"m":{"thinking":"adaptive"}}"#),
                ParseError::UnknownField,
            ),
            (
                local_provider_json(r#""model_metadata":{"m":{"refusal_fallback":"default"}}"#),
                ParseError::UnknownField,
            ),
            (
                anthropic_provider_json(r#","model_metadata":{"m":{"refusal_fallback":"always"}}"#),
                ParseError::InvalidModelMetadata,
            ),
            (
                r#"{"local":{"protocol":"openai-chat-completions","base_url":"https://example.com/v1","auth":{"type":"x-api-key","env":"KEY"}}}"#.to_owned(),
                ParseError::AuthNotSupportedByProtocol,
            ),
            (
                anthropic_provider_json(r#","anthropic_version":"latest""#),
                ParseError::InvalidAnthropicVersion,
            ),
            (
                anthropic_provider_json(r#","anthropic_version":20261021"#),
                ParseError::InvalidAnthropicVersion,
            ),
            (
                anthropic_provider_json(r#","thinking_binding":"keep""#),
                ParseError::InvalidThinkingBinding,
            ),
            (
                anthropic_provider_json(r#","cache_ttl":"30m""#),
                ParseError::InvalidCacheTtl,
            ),
            (
                local_provider_json(r#""cache_ttl":"1h""#),
                ParseError::UnknownField,
            ),
            (
                anthropic_provider_json(r#","model_metadata":{"m":{"thinking":"budget"}}"#),
                ParseError::InvalidModelMetadata,
            ),
            (
                anthropic_provider_json(
                    r#","model_metadata":{"m":{"reasoning_efforts":["high","high"]}}"#,
                ),
                ParseError::InvalidModelMetadata,
            ),
        ] {
            assert_eq!(Registry::parse_json(&json), Err(expected), "{json}");
        }
}

#[test]
fn the_protocol_and_the_key_header_are_part_of_a_binding_and_the_version_is_not() {
    let registry = Registry::parse_json(&anthropic_provider_json("")).expect("valid provider");
    let original = registry.get("claude").expect("claude").clone();
    let identity = original.binding_identity();

    let mut changed = original.clone();
    changed.protocol = Protocol::OpenaiChatCompletions {
        system_messages: SystemMessages::Separate,
        reasoning_effort: None,
        tool_choice_mode: ToolChoiceMode::Omit,
        fallback_models: Vec::new(),
        list_models: false,
    };
    assert_ne!(identity, changed.binding_identity());

    changed = original.clone();
    changed.auth = Auth::Bearer("ANTHROPIC_API_KEY".to_owned());
    assert_ne!(identity, changed.binding_identity());

    // A version bump must not orphan the sessions saved before it.
    changed = original;
    changed.protocol = Protocol::AnthropicMessages {
        anthropic_version: AnthropicVersion::new("2023-06-01").expect("version"),
        thinking_binding: ThinkingBinding::Unmanaged,
        cache_ttl: CacheTtl::OneHour,
    };
    assert_eq!(identity, changed.binding_identity());
}

#[test]
fn configured_provider_duplicate_keys_are_rejected_before_value_loses_evidence() {
    for json in [
        r#"{"local":{},"local":{}}"#,
        r#"{"local":{"protocol":1,"protocol":2}}"#,
        r#"{"local":{"auth":{"type":"none","type":"bearer"}}}"#,
        r#"{"local":{"model_metadata":{"model":{},"model":{}}}}"#,
        r#"{"local":{"model_metadata":{"model":{"supports_vision":true,"supports_vision":false}}}}"#,
        r#"{"local":{},"lo\u0063al":{}}"#,
    ] {
        assert_eq!(Registry::parse_json(json), Err(ParseError::DuplicateField), "{json}");
    }
}

#[test]
fn configured_provider_invalid_schemas_fail_explicitly() {
    let cases = [
        ("{", ParseError::InvalidJson),
        ("null", ParseError::InvalidObject),
        ("[]", ParseError::InvalidObject),
        (r#"{"":{}}"#, ParseError::InvalidProviderId),
        (r#"{"1local":{}}"#, ParseError::InvalidProviderId),
        (r#"{"local.host":{}}"#, ParseError::InvalidProviderId),
        (r#"{"local/host":{}}"#, ParseError::InvalidProviderId),
        (r#"{" local":{}}"#, ParseError::InvalidProviderId),
        (r#"{"GATEWAY":{}}"#, ParseError::ReservedProviderId),
        (r#"{"codex":{}}"#, ParseError::ReservedProviderId),
        (r#"{"Grok":{}}"#, ParseError::ReservedProviderId),
        (r#"{"local":null}"#, ParseError::InvalidObject),
        (r#"{"local":{}}"#, ParseError::MissingField),
        (r#"{"local":{"protocol":"responses"}}"#, ParseError::InvalidProtocol),
        (r#"{"local":{"protocol":false}}"#, ParseError::InvalidProtocol),
        (
            r#"{"local":{"protocol":"openai-chat-completions","base_url":null}}"#,
            ParseError::InvalidBaseUrl,
        ),
    ];
    for (json, expected) in cases {
        assert_eq!(Registry::parse_json(json), Err(expected), "{json}");
    }

    let dynamic_cases = [
        (
            local_provider_json(r#""secret":"not-allowed""#),
            ParseError::UnknownField,
        ),
        (
            local_provider_json(r#""tool_choice_mode":"auto""#),
            ParseError::InvalidToolChoiceMode,
        ),
        (
            local_provider_json(r#""tool_choice_mode":null"#),
            ParseError::InvalidToolChoiceMode,
        ),
        (
            local_provider_json(r#""reviewer_model":null"#),
            ParseError::InvalidModelId,
        ),
        (
            local_provider_json("\"reviewer_model\":\"\""),
            ParseError::InvalidModelId,
        ),
        (
            local_provider_json("\"reviewer_model\":\"bad\\nmodel\""),
            ParseError::InvalidModelId,
        ),
        (
            local_provider_json(r#""model_metadata":null"#),
            ParseError::InvalidObject,
        ),
        (
            local_provider_json(r#""model_metadata":{"":{}}"#),
            ParseError::InvalidModelId,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":[]}"#),
            ParseError::InvalidObject,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":{"context_window":0}}"#),
            ParseError::InvalidModelMetadata,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":{"context_window":-1}}"#),
            ParseError::InvalidModelMetadata,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":{"context_window":1.5}}"#),
            ParseError::InvalidModelMetadata,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":{"context_window":4294967296}}"#),
            ParseError::InvalidModelMetadata,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":{"max_output_tokens":null}}"#),
            ParseError::InvalidModelMetadata,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":{"max_output_tokens":"10"}}"#),
            ParseError::InvalidModelMetadata,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":{"context_window":1,"max_output_tokens":1}}"#),
            ParseError::InvalidModelMetadata,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":{"context_window":2,"max_output_tokens":3}}"#),
            ParseError::InvalidModelMetadata,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":{"supports_tool_use":1}}"#),
            ParseError::InvalidModelMetadata,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":{"supports_vision":null}}"#),
            ParseError::InvalidModelMetadata,
        ),
        (
            local_provider_json(r#""model_metadata":{"m":{"supports_search":true}}"#),
            ParseError::UnknownField,
        ),
    ];
    for (json, expected) in dynamic_cases {
        assert_eq!(Registry::parse_json(&json), Err(expected), "{json}");
    }
}

#[test]
fn configured_provider_auth_admits_only_explicit_none_or_a_portable_environment_slot() {
    let auth_cases = [
        ("null", ParseError::InvalidObject),
        ("{}", ParseError::MissingField),
        (r#"{"type":false}"#, ParseError::InvalidAuth),
        (r#"{"type":"basic"}"#, ParseError::InvalidAuth),
        (r#"{"type":"none","env":"KEY"}"#, ParseError::InvalidAuth),
        (r#"{"type":"none","env":null}"#, ParseError::InvalidAuth),
        (r#"{"type":"bearer"}"#, ParseError::MissingField),
        (r#"{"type":"bearer","env":null}"#, ParseError::InvalidEnvironmentName),
        (r#"{"type":"bearer","env":""}"#, ParseError::InvalidEnvironmentName),
        (r#"{"type":"bearer","env":"1KEY"}"#, ParseError::InvalidEnvironmentName),
        (
            r#"{"type":"bearer","env":"${KEY}"}"#,
            ParseError::InvalidEnvironmentName,
        ),
        (
            r#"{"type":"bearer","env":"KEY=secret"}"#,
            ParseError::InvalidEnvironmentName,
        ),
        (r#"{"type":"bearer","env":"KEY\n"}"#, ParseError::InvalidEnvironmentName),
        (
            r#"{"type":"bearer","env":"KEY","token":"literal"}"#,
            ParseError::UnknownField,
        ),
        (r#"{"type":"bearer","command":"get-key"}"#, ParseError::UnknownField),
    ];
    for (auth_json, expected) in auth_cases {
        let json = format!(
            r#"{{"local":{{"protocol":"openai-chat-completions","base_url":"https://example.com","auth":{auth_json}}}}}"#
        );
        assert_eq!(Registry::parse_json(&json), Err(expected), "{json}");
    }
    let auth: Auth =
        parse_auth(&serde_json::from_str(r#"{"type":"bearer","env":"_key_2"}"#).unwrap()).expect("valid bearer auth");
    assert_eq!(auth, Auth::Bearer("_key_2".to_owned()));
}

#[test]
fn configured_provider_scalar_bounds_and_minimum_input_budget() {
    validate_id(&"a".repeat(MAX_ID_BYTES)).expect("max id");
    validate_id("Local_2-test").expect("valid id");
    assert_eq!(
        validate_id(&"a".repeat(MAX_ID_BYTES + 1)),
        Err(ParseError::LimitExceeded)
    );
    validate_model_id(&"m".repeat(MAX_MODEL_BYTES)).expect("max model");
    validate_model_id("vendor/model:tag").expect("tagged model");
    validate_model_id("model with internal spaces").expect("internal spaces");
    assert_eq!(validate_model_id(" leading"), Err(ParseError::InvalidModelId));
    assert_eq!(validate_model_id("trailing "), Err(ParseError::InvalidModelId));
    assert_eq!(
        validate_model_id(&"m".repeat(MAX_MODEL_BYTES + 1)),
        Err(ParseError::LimitExceeded)
    );
    assert_eq!(validate_model_id("bad\u{fffd}"), Err(ParseError::InvalidModelId));
    let prefix = "https://example.com/";
    validate_url(&format!("{prefix}{}", "a".repeat(MAX_URL_BYTES - prefix.len()))).expect("max url");
    assert_eq!(
        validate_url(&format!("{prefix}{}", "a".repeat(MAX_URL_BYTES - prefix.len() + 1))),
        Err(ParseError::LimitExceeded)
    );
    for length in [MAX_ENV_BYTES, MAX_ENV_BYTES + 1] {
        let env = "E".repeat(MAX_ENV_BYTES + 1);
        let json = format!(
            r#"{{"local":{{"protocol":"openai-chat-completions","base_url":"https://example.com","auth":{{"type":"bearer","env":"{}"}}}}}}"#,
            &env[..length]
        );
        if length == MAX_ENV_BYTES {
            let registry = Registry::parse_json(&json).expect("max env");
            match &registry.get("local").expect("local").auth {
                Auth::Bearer(name) => assert_eq!(name.len(), MAX_ENV_BYTES),
                Auth::None | Auth::ApiKeyHeader(_) => panic!("expected bearer auth"),
            }
        } else {
            assert_eq!(Registry::parse_json(&json), Err(ParseError::LimitExceeded));
        }
    }
    let json = format!(
        r#"{{"local":{{{TEST_REQUIRED_FIELDS},"model_metadata":{{"small":{{"context_window":2,"max_output_tokens":1}},"large":{{"context_window":4294967295}},"output-only":{{"max_output_tokens":1}}}}}}}}"#
    );
    let registry = Registry::parse_json(&json).expect("metadata bounds");
    assert_eq!(
        registry
            .get("local")
            .expect("local")
            .model("large")
            .expect("large")
            .context_window,
        Some(u32::MAX)
    );
    assert!(
        registry
            .get("local")
            .expect("local")
            .model("output-only")
            .expect("output-only")
            .context_window
            .is_none()
    );
}

#[test]
fn configured_provider_registry_model_count_and_raw_input_bounds() {
    let definition: Value = serde_json::from_str(&format!("{{{TEST_REQUIRED_FIELDS}}}")).unwrap();
    let mut providers = Map::new();
    for index in 0..MAX_PROVIDERS {
        providers.insert(format!("local{index}"), definition.clone());
    }
    Registry::parse(&Value::Object(providers.clone())).expect("max providers");
    providers.insert("overflow".to_owned(), definition.clone());
    assert_eq!(
        Registry::parse(&Value::Object(providers.clone())),
        Err(ParseError::LimitExceeded)
    );

    let mut metadata = Map::new();
    for index in 0..MAX_MODELS {
        metadata.insert(format!("model/{index}"), Value::Object(Map::new()));
    }
    let mut definition_with_metadata = definition.clone();
    definition_with_metadata
        .as_object_mut()
        .unwrap()
        .insert("model_metadata".to_owned(), Value::Object(metadata.clone()));
    let mut one = Map::new();
    one.insert("local".to_owned(), definition_with_metadata.clone());
    Registry::parse(&Value::Object(one.clone())).expect("max models");
    metadata.insert("overflow".to_owned(), Value::Object(Map::new()));
    definition_with_metadata
        .as_object_mut()
        .unwrap()
        .insert("model_metadata".to_owned(), Value::Object(metadata));
    one.insert("local".to_owned(), definition_with_metadata);
    assert_eq!(Registry::parse(&Value::Object(one)), Err(ParseError::LimitExceeded));

    let mut raw = vec![b' '; MAX_JSON_BYTES + 1];
    raw[0] = b'{';
    raw[1] = b'}';
    let within = std::str::from_utf8(&raw[..MAX_JSON_BYTES]).unwrap();
    Registry::parse_json(within).expect("max json size");
    let over = std::str::from_utf8(&raw).unwrap();
    assert_eq!(Registry::parse_json(over), Err(ParseError::LimitExceeded));
    Registry::parse_json("{}").expect("empty providers");
}
#[test]
fn settings_auth_maps_to_the_credential_slot_the_resolver_reads() {
    let registry = Registry::parse_json(TEST_JSON).expect("valid providers");

    assert_eq!(
        registry.credential_slot("local"),
        Some(ConfiguredCredentialSlot::None),
        "a provider declaring no auth sends no Authorization header"
    );
    assert_eq!(
        registry.credential_slot("router"),
        Some(ConfiguredCredentialSlot::Bearer {
            env_var: "OPENROUTER_API_KEY".to_owned(),
        }),
        "a bearer provider names the variable, never the secret"
    );
}

#[test]
fn a_provider_the_settings_never_declared_has_no_credential_slot() {
    let registry = Registry::parse_json(TEST_JSON).expect("valid providers");

    assert_eq!(registry.credential_slot("missing"), None);
    assert_eq!(
        Registry::default().credential_slot("local"),
        None,
        "an empty registry knows no slots, which is not the same as a slot that sends nothing"
    );
}

const RESPONSES_REQUIRED_FIELDS: &str = r#""protocol":"openai-responses","base_url":"https://api.openai.com/v1","auth":{"type":"bearer","env":"OPENAI_API_KEY"}"#;

fn responses_provider_json(extra_fields: &str) -> String {
    format!(r#"{{"openai":{{{RESPONSES_REQUIRED_FIELDS}{extra_fields}}}}}"#)
}

#[test]
fn a_responses_provider_defaults_to_no_model_listing_and_posts_to_responses() {
    let registry = Registry::parse_json(&responses_provider_json("")).expect("valid provider");
    let openai = registry.get("openai").expect("openai");
    assert_eq!(openai.protocol, Protocol::OpenaiResponses { list_models: false });
    assert_eq!(openai.protocol.name(), "openai-responses");
    assert_eq!(openai.request_url(), "https://api.openai.com/v1/responses");
    let spec = openai.provider_spec();
    assert_eq!(
        spec.protocol,
        trogonai_harness_gateway::ConfiguredProtocol::OpenaiResponses { list_models: false }
    );
    assert_eq!(spec.auth, trogonai_harness_gateway::ConfiguredAuth::Bearer);
    assert_eq!(spec.responses_url(), "https://api.openai.com/v1/responses");
}

#[test]
fn a_responses_provider_takes_its_listing_pacing_session_and_model_settings() {
    let registry = Registry::parse_json(&responses_provider_json(
            r#","list_models":true,"min_request_interval_ms":250,"session_header":"x-session","reviewer_model":"gpt-6.2-mini","model_metadata":{"gpt-6.2":{"context_window":400000,"max_output_tokens":128000,"supports_tool_use":true,"reasoning_efforts":["low","medium","high","xhigh"]}}"#,
        ))
        .expect("valid provider");
    let openai = registry.get("openai").expect("openai");
    assert_eq!(openai.protocol, Protocol::OpenaiResponses { list_models: true });
    assert_eq!(openai.min_request_interval, Some(Duration::from_millis(250)));
    assert_eq!(openai.reviewer_model.as_deref(), Some("gpt-6.2-mini"));
    let spec = openai.provider_spec();
    assert_eq!(
        spec.session_header.as_ref().map(SessionHeader::as_str),
        Some("x-session")
    );
    let model = spec.model("gpt-6.2").expect("described model");
    assert_eq!(model.reasoning_efforts, ["low", "medium", "high", "xhigh"]);
    assert_eq!(model.context_window, Some(400_000));
    assert_eq!(model.supports_tool_use, Some(true));
}

#[test]
fn a_responses_provider_can_declare_image_input_per_model() {
    let registry = Registry::parse_json(&responses_provider_json(
        r#","model_metadata":{"camera":{"supports_vision":true},"plain":{"supports_vision":false}}"#,
    ))
    .expect("valid provider");
    let spec = registry.get("openai").expect("openai").provider_spec();
    assert_eq!(spec.model("camera").expect("camera").supports_vision, Some(true));
    assert_eq!(spec.model("plain").expect("plain").supports_vision, Some(false));
}

#[test]
fn a_responses_provider_refuses_the_x_api_key_auth_type() {
    assert_eq!(
        Registry::parse_json(
            r#"{"openai":{"protocol":"openai-responses","base_url":"https://api.openai.com/v1","auth":{"type":"x-api-key","env":"OPENAI_API_KEY"}}}"#
        ),
        Err(ParseError::AuthNotSupportedByProtocol)
    );
}

#[test]
fn a_responses_provider_without_auth_parses() {
    let registry = Registry::parse_json(
        r#"{"proxy":{"protocol":"openai-responses","base_url":"http://localhost:8080/v1","auth":{"type":"none"}}}"#,
    )
    .expect("valid provider");
    assert_eq!(registry.credential_slot("proxy"), Some(ConfiguredCredentialSlot::None));
}

#[test]
fn settings_of_other_protocols_are_unknown_on_a_responses_provider() {
    for field in [
        r#","tool_choice_mode":"send""#,
        r#","system_messages":"single""#,
        r#","fallback_models":["gpt-6.2-mini"]"#,
        r#","plan_usage":"opencode""#,
        r#","anthropic_version":"2023-06-01""#,
        r#","thinking_binding":"off""#,
        r#","model_metadata":{"gpt-6.2":{"thinking":"omitted"}}"#,
    ] {
        assert_eq!(
            Registry::parse_json(&responses_provider_json(field)),
            Err(ParseError::UnknownField),
            "{field}"
        );
    }
}

#[test]
fn a_responses_provider_refuses_a_list_models_that_is_not_a_boolean() {
    assert_eq!(
        Registry::parse_json(&responses_provider_json(r#","list_models":"yes""#)),
        Err(ParseError::InvalidListModels)
    );
}

#[test]
fn reasoning_efforts_are_still_unknown_on_a_chat_completions_provider() {
    assert_eq!(
        Registry::parse_json(&local_provider_json(
            r#""model_metadata":{"m":{"reasoning_efforts":["high"]}}"#
        )),
        Err(ParseError::UnknownField)
    );
}

#[test]
fn the_responses_protocol_is_part_of_the_binding_identity_and_its_listing_is_not() {
    let chat = Registry::parse_json(
            r#"{"openai":{"protocol":"openai-chat-completions","base_url":"https://api.openai.com/v1","auth":{"type":"bearer","env":"OPENAI_API_KEY"}}}"#,
        )
        .expect("valid provider");
    let responses = Registry::parse_json(&responses_provider_json("")).expect("valid provider");
    let listing = Registry::parse_json(&responses_provider_json(r#","list_models":true"#)).expect("valid provider");
    let identity = responses.get("openai").expect("openai").binding_identity();
    assert_ne!(
        identity,
        chat.get("openai").expect("openai").binding_identity(),
        "a session saved under chat completions does not resume on the Responses protocol"
    );
    assert_eq!(
        identity,
        listing.get("openai").expect("openai").binding_identity(),
        "asking for the model list does not change which provider a session is bound to"
    );
    assert_eq!(
        hex(identity),
        hex({
            let mut hash = Sha256::new();
            hash.update(b"trogonai-configured-provider-v1");
            for part in [
                "openai",
                "openai-responses",
                "https://api.openai.com/v1",
                "bearer",
                "OPENAI_API_KEY",
            ] {
                hash_part(&mut hash, part);
            }
            hash.finalize().into()
        })
    );
}
