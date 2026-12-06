use super::*;

#[test]
fn anthropic_limits_match_the_documented_bedrock_vertex_floor() {
    let limits = ProviderImageLimits::for_family(ImageProviderFamily::Anthropic);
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
    let limits = ProviderImageLimits::for_family(ImageProviderFamily::OpenAi);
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
    let limits = ProviderImageLimits::for_family(ImageProviderFamily::Gemini);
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
    let limits = ProviderImageLimits::for_family(ImageProviderFamily::Grok);
    assert_eq!(limits.max_encoded_bytes, 20 * 1024 * 1024);
    assert_eq!(limits.max_dimension_px, None);
    assert_eq!(limits.max_images_per_request, MAX_TOOL_IMAGES);
    assert_eq!(limits.source, "https://docs.x.ai/docs/guides/image-understanding");
}

#[test]
fn zai_limits_match_the_documented_values() {
    let limits = ProviderImageLimits::for_family(ImageProviderFamily::Zai);
    assert_eq!(limits.max_encoded_bytes, 5 * 1024 * 1024);
    assert_eq!(limits.max_dimension_px, Some(6000));
    assert_eq!(limits.max_images_per_request, 50);
    assert_eq!(limits.source, "https://docs.z.ai/api-reference/llm/chat-completion");
}

#[test]
fn unknown_family_and_the_conservative_fallback_share_the_floor_values() {
    let unknown = ProviderImageLimits::for_family(ImageProviderFamily::Unknown);
    let fallback = ProviderImageLimits::conservative_fallback();
    assert_eq!(unknown.max_encoded_bytes, fallback.max_encoded_bytes);
    assert_eq!(unknown.max_dimension_px, fallback.max_dimension_px);
    assert_eq!(unknown.max_images_per_request, fallback.max_images_per_request);
    assert_eq!(fallback.max_encoded_bytes, 5 * 1024 * 1024);
    assert_eq!(fallback.max_dimension_px, Some(2000));
    assert_eq!(fallback.max_images_per_request, MAX_TOOL_IMAGES);
}

#[test]
fn built_in_routes_map_to_their_vendor_family() {
    assert_eq!(family_for_provider(&ProviderId::Codex), ImageProviderFamily::OpenAi);
    assert_eq!(family_for_provider(&ProviderId::Grok), ImageProviderFamily::Grok);
    assert_eq!(family_for_provider(&ProviderId::Gateway), ImageProviderFamily::Unknown);
}

#[test]
fn a_configured_provider_is_matched_by_a_case_insensitive_substring_of_its_label() {
    let anthropic = ProviderId::parse("anthropic-direct").expect("valid configured id");
    assert_eq!(family_for_provider(&anthropic), ImageProviderFamily::Anthropic);

    let unrecognized = ProviderId::parse("my-custom-llm").expect("valid configured id");
    assert_eq!(family_for_provider(&unrecognized), ImageProviderFamily::Unknown);
}

#[test]
fn a_provider_qualified_model_slug_names_its_vendor_family() {
    assert_eq!(
        family_for_model("anthropic/claude-opus-4"),
        ImageProviderFamily::Anthropic
    );
    assert_eq!(family_for_model("openai/gpt-4.1"), ImageProviderFamily::OpenAi);
    assert_eq!(family_for_model("google/gemini-2.5-flash"), ImageProviderFamily::Gemini);
    assert_eq!(family_for_model("x-ai/grok-4"), ImageProviderFamily::Grok);
    assert_eq!(family_for_model("z-ai/glm-4.6"), ImageProviderFamily::Zai);
    assert_eq!(family_for_model("mistral/mistral-large"), ImageProviderFamily::Unknown);
}
