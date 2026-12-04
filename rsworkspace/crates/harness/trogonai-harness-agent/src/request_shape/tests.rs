use super::*;
use trogonai_harness_gateway::{GatewayMetadata, ModelFeatures, Reasoning, ReasoningEfforts};

fn tokens(count: u32) -> Option<NonZeroU32> {
    NonZeroU32::new(count)
}

fn capabilities(context_window: Option<u32>, max_output_tokens: Option<u32>) -> Capabilities {
    Capabilities::resolve(
        "acme/nonexistent",
        Some(&GatewayMetadata {
            reasoning: Reasoning::default(),
            features: ModelFeatures::default(),
            context_window: context_window.and_then(NonZeroU32::new),
            max_output_tokens: max_output_tokens.and_then(NonZeroU32::new),
        }),
    )
}

#[test]
fn length_resend_only_uses_a_catalogued_lower_effort() {
    let mut caps = capabilities(None, None);
    assert_eq!(length_resend_effort(&caps, &ReasoningEffort::Auto), None);
    caps = Capabilities::resolve(
        "rust/fixture1",
        Some(&GatewayMetadata {
            reasoning: Reasoning::declared(
                true,
                ReasoningEfforts::new([
                    "none".parse().unwrap(),
                    "minimal".parse().unwrap(),
                    "low".parse().unwrap(),
                    "high".parse().unwrap(),
                ]),
            ),
            ..Default::default()
        }),
    );
    for (current, expected) in [
        ("auto", Some("low")),
        ("unlisted", Some("low")),
        ("high", Some("low")),
        ("low", None),
        ("minimal", None),
        ("none", None),
    ] {
        let current = if current == "auto" {
            ReasoningEffort::Auto
        } else {
            current.parse().unwrap()
        };
        let actual = length_resend_effort(&caps, &current);
        assert_eq!(actual.as_ref().map(ReasoningEffort::label), expected);
    }
}

#[test]
fn an_empty_reply_retry_limit_is_bounded_by_a_known_window() {
    for (window, expected) in [(None, tokens(32_768)), (Some(65_536), tokens(8_192)), (Some(7), None)] {
        assert_eq!(empty_length_retry_output_tokens(&capabilities(window, None)), expected);
    }
}

#[test]
fn the_output_limit_follows_the_capability_bounds() {
    let cases = [
        (None, None, None),
        (None, Some(32_000), tokens(32_000)),
        (Some(256_000), None, None),
        (Some(256_000), Some(32_000), tokens(32_000)),
        (Some(1_000_000), Some(1_000_000), tokens(32_768)),
        (Some(1_048_576), Some(1_048_576), tokens(32_768)),
        (Some(131_072), Some(131_072), tokens(16_384)),
        (Some(128_000), Some(256_000), tokens(16_000)),
    ];
    for (window, advertised, expected) in cases {
        assert_eq!(
            request_max_output_tokens(&capabilities(window, advertised)),
            expected,
            "window {window:?} advertised {advertised:?}"
        );
    }
}

#[test]
fn a_window_too_small_to_share_asks_for_and_reserves_nothing() {
    let budget = OutputBudget::of(&capabilities(Some(7), Some(7)));

    assert_eq!(budget, OutputBudget::Unset);
    assert_eq!(budget.reserved(), 0);
    assert_eq!(OutputBudget::of(&capabilities(Some(8), Some(8))).requested(), tokens(1));
}

#[test]
fn every_bounded_cap_is_positive_and_leaves_room_in_the_window() {
    for window in [1_u32, 7, 8, 9, 64, 1_000, 262_143, 262_144, 262_145, u32::MAX] {
        for advertised in [window, window.saturating_add(1), u32::MAX] {
            let budget = OutputBudget::of(&capabilities(Some(window), Some(advertised)));
            if let Some(requested) = budget.requested() {
                assert!(requested.get() < window, "window {window} advertised {advertised}");
                assert!(requested.get() <= FULL_WINDOW_OUTPUT_TOKENS);
            }
        }
    }
}

#[test]
fn an_ordinary_request_needs_nothing_resolved() {
    assert!(!requires_resolved_request_capabilities(
        false,
        &ReasoningEffort::Auto,
        false,
        &capabilities(None, None)
    ));
}

#[test]
fn images_always_need_the_real_answer() {
    assert!(requires_resolved_request_capabilities(
        true,
        &ReasoningEffort::Auto,
        false,
        &capabilities(None, None)
    ));
}

#[test]
fn an_unoffered_control_needs_the_real_answer() {
    let plain = capabilities(None, None);
    let high = "high".parse::<ReasoningEffort>().expect("a named effort");
    assert!(requires_resolved_request_capabilities(false, &high, false, &plain));
    assert!(requires_resolved_request_capabilities(
        false,
        &ReasoningEffort::Auto,
        true,
        &plain
    ));

    let offered = Capabilities::resolve(
        "acme/nonexistent",
        Some(&GatewayMetadata {
            reasoning: Reasoning::declared(true, ReasoningEfforts::new([high.clone()])),
            features: ModelFeatures {
                fast_mode: true,
                ..ModelFeatures::default()
            },
            context_window: None,
            max_output_tokens: None,
        }),
    );
    assert!(!requires_resolved_request_capabilities(false, &high, true, &offered));
}
