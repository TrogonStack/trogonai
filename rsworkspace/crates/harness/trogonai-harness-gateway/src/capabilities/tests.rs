use trogonai_harness_types::EffortName;

use super::*;

fn effort(name: &str) -> ReasoningEffort {
    name.parse().expect("a nameable effort level")
}

fn window(size: u32) -> Option<NonZeroU32> {
    NonZeroU32::new(size)
}

fn everything_declared() -> GatewayMetadata {
    GatewayMetadata {
        reasoning: Reasoning::declared(false, ReasoningEfforts::new([effort("future-tier"), effort("high")])),
        features: ModelFeatures {
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            fast_mode: true,
            tool_use: true,
            vision: true,
            file_input: true,
            web_search: true,
            explicit_caching: true,
            implicit_caching: true,
        },
        context_window: window(300_000),
        max_output_tokens: window(32_000),
    }
}

#[test]
fn a_model_name_gives_up_its_identity_but_never_a_control() {
    for (model, intrinsic_fast) in [
        ("openai/gpt-5.6-sol", false),
        ("anthropic/claude-opus-4.8", false),
        ("zai/glm-5.2", false),
        ("zai/glm-5.2-fast", true),
        ("provider/breakfast", false),
    ] {
        let capabilities = Capabilities::for_model(model);
        assert!(!capabilities.reasoning().is_supported(), "{model}");
        assert!(capabilities.reasoning().options().is_empty(), "{model}");
        assert!(!capabilities.features().fast_mode, "{model}");
        assert_eq!(capabilities.intrinsic_fast(), intrinsic_fast, "{model}");
        assert_eq!(capabilities.context_window(), None, "{model}");
    }
}

#[test]
fn the_catalog_answer_wins_and_the_fallback_keeps_what_it_did_not_cover() {
    let metadata = everything_declared();
    let fallback = Capabilities::for_model("anthropic/claude-future-fast")
        .with_context_window(window(200_000))
        .with_parallel_tool_calls(true);
    let capabilities = fallback.merge(Some(&metadata));

    assert!(capabilities.reasoning().is_supported());
    assert_eq!(
        capabilities.reasoning().options(),
        vec![ReasoningEffort::Auto, effort("future-tier"), effort("high"),]
    );
    assert_eq!(capabilities.features(), metadata.features);
    assert_eq!(capabilities.context_window(), window(300_000));
    assert_eq!(capabilities.max_output_tokens(), window(32_000));
    assert!(
        capabilities.intrinsic_fast(),
        "which variant a model is, the catalog was not asked"
    );
    assert_eq!(
        capabilities.parallel_tool_calls(),
        Some(true),
        "a control the catalog does not speak to stays as the route asserted it"
    );
}

#[test]
fn how_a_model_takes_an_image_is_unknown_until_a_catalog_says() {
    assert_eq!(
        Capabilities::for_model("provider/unknown").image_input_support(),
        ImageInputSupport::Unknown
    );

    for file_input in [false, true] {
        let sighted = Capabilities::default().merge(Some(&GatewayMetadata {
            features: ModelFeatures {
                vision: true,
                file_input,
                ..ModelFeatures::default()
            },
            ..GatewayMetadata::default()
        }));
        assert_eq!(
            sighted.image_input_support(),
            ImageInputSupport::Native,
            "reading images is vision alone; file_input covers documents (file_input = {file_input})"
        );

        let blind = Capabilities::default().merge(Some(&GatewayMetadata {
            features: ModelFeatures {
                vision: false,
                file_input,
                ..ModelFeatures::default()
            },
            ..GatewayMetadata::default()
        }));
        assert_eq!(
            blind.image_input_support(),
            ImageInputSupport::NonNative,
            "no vision means no native images (file_input = {file_input})"
        );
    }
}

#[test]
fn caching_is_the_requests_to_ask_for_and_not_the_models_to_offer() {
    let capabilities = Capabilities::resolve("anthropic/claude-any", None);

    assert!(
        !capabilities
            .provider_options(&ReasoningEffort::Auto, false)
            .prompt_caching,
        "no model name earns a cache point"
    );
}

#[test]
fn naming_levels_is_itself_the_claim_that_a_model_reasons() {
    let reasoning = Reasoning::declared(false, ReasoningEfforts::new([effort("high")]));

    assert!(
        reasoning.is_supported(),
        "a model offering levels reasons, whatever the flag beside them said"
    );
    assert_eq!(
        reasoning,
        Reasoning::Selectable(ReasoningEfforts::new([effort("high")]).expect("one level"))
    );
}

#[test]
fn reasoning_without_levels_offers_no_control_to_pick_from() {
    let implicit = Reasoning::declared(true, None);

    assert!(implicit.is_supported());
    assert!(implicit.options().is_empty());
    assert!(implicit.allows(&ReasoningEffort::Auto));
    assert!(!implicit.allows(&effort("high")));
}

#[test]
fn an_empty_level_list_is_not_a_selectable_model() {
    assert!(ReasoningEfforts::new([]).is_none());
}

#[test]
fn no_more_levels_are_kept_than_a_picker_will_show() {
    let declared: Vec<_> = (0..MAX_REASONING_OPTIONS + 4)
        .map(|index| effort(&format!("level-{index}")))
        .collect();
    let kept = ReasoningEfforts::new(declared).expect("some levels");

    assert_eq!(kept.levels().len(), MAX_REASONING_OPTIONS);
    assert_eq!(kept.levels()[0], effort("level-0"));
}

#[test]
fn the_picker_prepends_the_default_and_keeps_the_gateway_order() {
    let reasoning = Reasoning::declared(true, ReasoningEfforts::new([effort("future-tier"), effort("high")]));

    assert_eq!(reasoning.options().len(), 3);
    assert!(reasoning.option_at(0).is_default());
    assert_eq!(reasoning.option_at(1).display_label(), "future-tier");
    assert_eq!(reasoning.option_at(2).display_label(), "high");
    assert_eq!(reasoning.selected_index(&effort("future-tier")), 1);
    assert_eq!(reasoning.selected_index(&effort("high")), 2);
}

#[test]
fn a_level_the_model_stopped_offering_selects_the_default_instead() {
    let reasoning = Reasoning::declared(true, ReasoningEfforts::new([effort("future-tier")]));

    assert_eq!(reasoning.selected_index(&effort("stale")), 0);
    assert!(reasoning.option_at(0).is_default());
    assert!(!reasoning.allows(&effort("stale")));
}

#[test]
fn request_controls_are_a_total_and_fail_closed_state_machine() {
    let declared = || Reasoning::declared(true, ReasoningEfforts::new([effort("future-tier")]));
    let fast_only = || GatewayMetadata {
        features: ModelFeatures {
            fast_mode: true,
            ..ModelFeatures::default()
        },
        ..GatewayMetadata::default()
    };
    let cases: [(GatewayMetadata, ReasoningEffort, bool, Option<&str>, bool); 7] = [
        (GatewayMetadata::default(), ReasoningEffort::Auto, false, None, false),
        (GatewayMetadata::default(), effort("future-tier"), true, None, false),
        (
            GatewayMetadata {
                reasoning: declared(),
                ..GatewayMetadata::default()
            },
            ReasoningEffort::Auto,
            false,
            None,
            false,
        ),
        (
            GatewayMetadata {
                reasoning: declared(),
                ..GatewayMetadata::default()
            },
            effort("future-tier"),
            false,
            Some("future-tier"),
            false,
        ),
        (
            GatewayMetadata {
                reasoning: declared(),
                ..GatewayMetadata::default()
            },
            effort("stale"),
            false,
            None,
            false,
        ),
        (fast_only(), ReasoningEffort::Auto, true, None, true),
        (
            GatewayMetadata {
                reasoning: declared(),
                ..fast_only()
            },
            effort("future-tier"),
            true,
            Some("future-tier"),
            true,
        ),
    ];

    for (metadata, asked, fast_mode, expected_effort, expected_fast) in cases {
        let resolved = Capabilities::resolve("zai/glm", Some(&metadata)).provider_options(&asked, fast_mode);
        assert_eq!(
            resolved.reasoning.as_ref().map(EffortName::as_str),
            expected_effort,
            "asking {asked} of {metadata:?}"
        );
        assert_eq!(resolved.fast, expected_fast, "asking {asked} of {metadata:?}");
    }
}

#[test]
fn repeating_the_transitions_never_lets_an_unsupported_control_through() {
    let levels = || ReasoningEfforts::new([effort("future-tier"), effort("high")]);
    let states: [(GatewayMetadata, ReasoningEffort, bool); 4] = [
        (GatewayMetadata::default(), ReasoningEffort::Auto, false),
        (GatewayMetadata::default(), effort("future-tier"), true),
        (
            GatewayMetadata {
                reasoning: Reasoning::declared(true, levels()),
                ..GatewayMetadata::default()
            },
            effort("future-tier"),
            true,
        ),
        (
            GatewayMetadata {
                reasoning: Reasoning::declared(true, levels()),
                features: ModelFeatures {
                    fast_mode: true,
                    ..ModelFeatures::default()
                },
                ..GatewayMetadata::default()
            },
            effort("high"),
            true,
        ),
    ];

    for transition in 0..1_000 {
        let (metadata, asked, fast_mode) = &states[transition % states.len()];
        let capabilities = Capabilities::resolve("zai/glm", Some(metadata));
        let resolved = capabilities.provider_options(asked, *fast_mode);

        if let Some(name) = resolved.reasoning {
            let sent = ReasoningEffort::Named(name);
            assert!(capabilities.reasoning().allows(&sent));
            assert_eq!(&sent, asked);
        }
        assert!(!resolved.fast || (*fast_mode && capabilities.features().fast_mode));
    }
}

#[test]
fn a_catalog_window_replaces_the_one_the_route_guessed() {
    let fallback = Capabilities::for_model("anthropic/claude-any").with_context_window(window(200_000));
    let widened = fallback.clone().merge(Some(&GatewayMetadata {
        context_window: window(400_000),
        ..GatewayMetadata::default()
    }));
    let silent = fallback.merge(Some(&GatewayMetadata::default()));

    assert_eq!(widened.context_window(), window(400_000));
    assert_eq!(
        silent.context_window(),
        window(200_000),
        "a catalog that names no window leaves the route's guess standing"
    );
}
