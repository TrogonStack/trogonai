use super::*;

#[test]
fn a_half_the_provider_did_not_report_keeps_the_estimate_it_had() {
    let estimated = TurnTokens {
        input: TokenCount::Estimated(100),
        output: TokenCount::Estimated(40),
    };
    let partial = ProviderUsage {
        input_tokens: None,
        output_tokens: Some(37),
        ..ProviderUsage::default()
    };

    let confirmed = partial.confirming(estimated);
    assert_eq!(confirmed.input, TokenCount::Estimated(100));
    assert!(confirmed.output.is_exact());
    assert_eq!(confirmed.output.value(), 37);
}

#[test]
fn a_provider_that_reported_nothing_is_not_a_provider_that_reported_zero() {
    let silent = ProviderUsage::default();
    assert!(!silent.is_reported());
    assert!(
        ProviderUsage {
            input_tokens: Some(0),
            output_tokens: None,
            ..ProviderUsage::default()
        }
        .is_reported()
    );
}

#[test]
fn a_cache_count_refines_a_counted_turn_rather_than_counting_one() {
    let cache_only = ProviderUsage {
        cache_read_tokens: Some(2_048),
        cache_write_tokens: Some(512),
        reasoning_tokens: Some(64),
        ..ProviderUsage::default()
    };

    assert!(!cache_only.is_reported());
    assert_eq!(
        cache_only.confirming(TurnTokens {
            input: TokenCount::Estimated(100),
            output: TokenCount::Estimated(40),
        }),
        TurnTokens {
            input: TokenCount::Estimated(100),
            output: TokenCount::Estimated(40),
        }
    );
}

#[test]
fn tool_usage_adds_up_across_the_tools_of_a_turn() {
    let search = ToolUsage {
        input_tokens: 10,
        output_tokens: 5,
        web_search_requests: 2,
    };
    let fetch = ToolUsage {
        input_tokens: 3,
        output_tokens: 1,
        web_search_requests: 0,
    };

    let total = search.saturating_add(fetch);
    assert_eq!(total.input_tokens, 13);
    assert_eq!(total.web_search_requests, 2);
}

#[test]
fn estimate_poisons_the_sum() {
    let sum = TokenCount::Exact(10).saturating_add(TokenCount::Estimated(5));
    assert_eq!(sum, TokenCount::Estimated(15));
}

#[test]
fn exact_pair_stays_exact() {
    let sum = TokenCount::Exact(10).saturating_add(TokenCount::Exact(5));
    assert_eq!(sum, TokenCount::Exact(15));
}

#[test]
fn confirmation_overrides_an_estimate() {
    assert_eq!(TokenCount::Estimated(99).confirmed(12), TokenCount::Exact(12));
}
