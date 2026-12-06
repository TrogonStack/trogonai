use super::*;

fn window(size: u32) -> Option<NonZeroU32> {
    NonZeroU32::new(size)
}

#[test]
fn the_route_owns_every_vendor_guess_and_the_core_owns_none() {
    assert!(!capabilities_for_model("moonshotai/kimi-k3").intrinsic_fast());
    assert!(capabilities_for_model("moonshotai/kimi-k3-fast").intrinsic_fast());
    assert!(capabilities_for_model("anthropic/claude-opus-4.8-fast").intrinsic_fast());
    assert!(
        !capabilities_for_model("moonshotai/kimi-k3-fast").features().fast_mode,
        "already being the fast variant is not an offer to go faster still"
    );
    assert_eq!(
        capabilities_for_model("anthropic/claude-opus-4.8").context_window(),
        window(1_000_000)
    );
    assert_eq!(capabilities_for_model("xai/grok-4").parallel_tool_calls(), Some(true));
    assert_eq!(
        Capabilities::for_model("anthropic/claude-any").context_window(),
        None,
        "the core keeps no vendor policy of its own"
    );
}

#[test]
fn a_window_is_read_off_the_family_and_nothing_else() {
    assert_eq!(context_window_size("anthropic/claude-haiku-4.5"), window(200_000));
    assert_eq!(context_window_size("openai/GPT-5.6-sol"), window(256_000));
    assert_eq!(context_window_size("openai/o3-pro"), window(200_000));
    assert_eq!(context_window_size("openai/gpt-4.1"), window(128_000));
    assert_eq!(context_window_size("xai/grok-4"), window(131_072));
    assert_eq!(context_window_size("google/gemini-3-pro"), window(1_000_000));
    assert_eq!(context_window_size("moonshotai/kimi-k3"), None);
}

#[test]
fn gateway_provider_options_follow_the_model_policy() {
    let options = resolve_gateway_provider_options("xai/grok-4", &ReasoningEffort::Auto, false);

    assert_eq!(options.parallel_tool_calls, Some(true));
    assert!(!options.fast);
}
