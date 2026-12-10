use super::*;

fn model(slug: &str) -> ModelId {
    ModelId::new(slug).expect("valid model id")
}

fn configured(label: &str) -> ProviderId {
    ProviderId::parse(label).expect("valid configured id")
}

#[test]
fn anthropic_limits_match_the_documented_bedrock_vertex_floor() {
    let limits = ProviderImageLimits::for_family(ModelFamily::Anthropic);
    assert_eq!(limits.max_encoded_bytes, 5 * 1024 * 1024);
    assert_eq!(limits.max_dimension_px, Some(8000));
    assert_eq!(limits.max_images_per_request, 100);
    assert_eq!(
        limits.source,
        "https://platform.claude.com/docs/en/build-with-claude/vision"
    );
}

#[test]
fn openai_limits_fall_back_to_the_conservative_byte_and_dimension_bounds() {
    let limits = ProviderImageLimits::for_family(ModelFamily::OpenAi);
    assert_eq!(limits.max_encoded_bytes, 5 * 1024 * 1024);
    assert_eq!(limits.max_dimension_px, None);
    assert_eq!(limits.max_images_per_request, 1500);
    assert_eq!(
        limits.source,
        "https://developers.openai.com/api/docs/guides/images-vision"
    );
}

#[test]
fn gemini_limits_fall_back_to_the_conservative_byte_bound() {
    let limits = ProviderImageLimits::for_family(ModelFamily::Gemini);
    assert_eq!(limits.max_encoded_bytes, 5 * 1024 * 1024);
    assert_eq!(limits.max_dimension_px, None);
    assert_eq!(limits.max_images_per_request, 3600);
    assert_eq!(
        limits.source,
        "https://ai.google.dev/gemini-api/docs/image-understanding"
    );
}

#[test]
fn grok_limits_match_the_documented_byte_bound_and_fall_back_on_count() {
    let limits = ProviderImageLimits::for_family(ModelFamily::Grok);
    assert_eq!(limits.max_encoded_bytes, 20 * 1024 * 1024);
    assert_eq!(limits.max_dimension_px, None);
    assert_eq!(limits.max_images_per_request, 8);
    assert_eq!(limits.source, "https://docs.x.ai/docs/guides/image-understanding");
}

#[test]
fn zai_limits_match_the_documented_values() {
    let limits = ProviderImageLimits::for_family(ModelFamily::Zai);
    assert_eq!(limits.max_encoded_bytes, 5 * 1024 * 1024);
    assert_eq!(limits.max_dimension_px, Some(6000));
    assert_eq!(limits.max_images_per_request, 50);
    assert_eq!(limits.source, "https://docs.z.ai/api-reference/llm/chat-completion");
}

#[test]
fn unknown_family_and_the_conservative_fallback_share_the_floor_values() {
    let unknown = ProviderImageLimits::for_family(ModelFamily::Unknown);
    let fallback = ProviderImageLimits::conservative_fallback();
    assert_eq!(unknown, fallback);
    assert_eq!(fallback.max_encoded_bytes, 5 * 1024 * 1024);
    assert_eq!(fallback.max_dimension_px, Some(2000));
    assert_eq!(fallback.max_images_per_request, 8);
}

#[test]
fn every_family_resolves_to_its_own_profile_id_and_limits() {
    for (slug, id, family) in [
        ("anthropic/claude-opus-4", "family/anthropic", ModelFamily::Anthropic),
        ("openai/gpt-4.1", "family/openai", ModelFamily::OpenAi),
        ("google/gemini-2.5-flash", "family/gemini", ModelFamily::Gemini),
        ("x-ai/grok-4", "family/grok", ModelFamily::Grok),
        ("z-ai/glm-4.6", "family/zai", ModelFamily::Zai),
        ("mistral/mistral-large", "default", ModelFamily::Unknown),
    ] {
        let profile = ModelProfile::for_model(&model(slug));
        assert_eq!(
            profile,
            ModelProfile {
                id,
                family,
                image_limits: ProviderImageLimits::for_family(family),
                sends_request_user_agent: false,
            },
            "{slug}"
        );
    }
}

#[test]
fn a_model_slug_is_matched_by_a_case_insensitive_substring() {
    assert_eq!(
        ModelProfile::for_model(&model("Claude-Sonnet")).family,
        ModelFamily::Anthropic
    );
    assert_eq!(
        ModelProfile::for_model(&model("gpt-5-codex")).family,
        ModelFamily::OpenAi
    );
    assert_eq!(ModelProfile::for_model(&model("xai/grok-4")).family, ModelFamily::Grok);
    assert_eq!(ModelProfile::for_model(&model("zai/glm-5.1")).family, ModelFamily::Zai);
    assert_eq!(ModelProfile::for_model(&model("Z.AI/glm")).family, ModelFamily::Zai);
}

#[test]
fn only_glm_5_2_sends_the_request_user_agent() {
    let glm = ModelProfile::for_model(&model("zai/glm-5.2"));
    assert_eq!(glm.id, "model/zai/glm-5.2");
    assert_eq!(glm.family, ModelFamily::Zai);
    assert_eq!(glm.image_limits, ProviderImageLimits::for_family(ModelFamily::Zai));
    assert!(glm.sends_request_user_agent);

    for slug in [
        "zai/glm-5.1",
        "zai/glm-5.2-fast",
        "ZAI/GLM-5.2",
        "anthropic/claude-opus-4.8",
        "poolside/laguna-s-2.1-free",
    ] {
        assert!(
            !ModelProfile::for_model(&model(slug)).sends_request_user_agent,
            "{slug}"
        );
    }
    assert!(ModelProfile::for_route(&ProviderId::Gateway, &model("zai/glm-5.2")).sends_request_user_agent);
}

#[test]
fn a_route_decides_the_family_only_when_the_model_names_none() {
    let unknown = model("some-unmapped-vendor/their-model");

    let codex = ModelProfile::for_route(&ProviderId::Codex, &unknown);
    assert_eq!(codex.id, "family/openai");
    assert_eq!(codex.image_limits, ProviderImageLimits::for_family(ModelFamily::OpenAi));

    let grok = ModelProfile::for_route(&ProviderId::Grok, &unknown);
    assert_eq!(grok.id, "family/grok");
    assert_eq!(grok.family, ModelFamily::Grok);

    assert_eq!(ModelProfile::for_route(&ProviderId::Gateway, &unknown).id, "default");
    assert_eq!(
        ModelProfile::for_route(&configured("anthropic-direct"), &unknown).family,
        ModelFamily::Anthropic
    );
    assert_eq!(
        ModelProfile::for_route(&configured("my-custom-llm"), &unknown).family,
        ModelFamily::Unknown
    );

    let named = ModelProfile::for_route(&ProviderId::Codex, &model("anthropic/claude-opus-4"));
    assert_eq!(named.family, ModelFamily::Anthropic);
}

#[test]
fn a_model_alone_ignores_what_its_route_would_say() {
    assert_eq!(ModelProfile::for_model(&model("gpt-5")).family, ModelFamily::Unknown);
    assert_eq!(
        ModelProfile::for_route(&ProviderId::Codex, &model("gpt-5")).family,
        ModelFamily::OpenAi
    );
}

#[test]
fn every_family_has_a_distinct_name() {
    let mut names: Vec<&str> = ModelFamily::ALL.into_iter().map(ModelFamily::name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), ModelFamily::ALL.len());
}
