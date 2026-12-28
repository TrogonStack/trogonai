use trogon_session_store::SessionError;
use trogonai_harness_types::ProviderUsage;

use super::session_token_usage;

fn reported(
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    reasoning: Option<u64>,
    charged_micros: Option<u64>,
) -> ProviderUsage {
    ProviderUsage {
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        reasoning_tokens: reasoning,
        charged_micros,
    }
}

#[test]
fn absent_usage_stays_absent() {
    assert!(matches!(session_token_usage(&ProviderUsage::default()), Ok(None)));
}

#[test]
fn input_and_output_map_without_inventing_a_cost() {
    let Ok(Some(usage)) = session_token_usage(&reported(Some(3), Some(1), None, None, None, None)) else {
        panic!("expected mapped token usage");
    };
    assert_eq!(usage.input_tokens, Some(3));
    assert_eq!(usage.output_tokens, Some(1));
    assert!(!usage.cost.is_set());
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.cache_read_tokens, None);
    assert_eq!(usage.reasoning_tokens, None);
}

#[test]
fn reported_charge_maps_to_usd_cost_without_a_rate() {
    let Ok(Some(usage)) = session_token_usage(&reported(Some(12), Some(4), None, None, None, Some(4_120))) else {
        panic!("expected charged usage");
    };
    assert_eq!(usage.input_tokens, Some(12));
    assert_eq!(usage.output_tokens, Some(4));
    let Some(cost) = usage.cost.as_option() else {
        panic!("expected recorded cost");
    };
    assert_eq!(cost.amount_micros, 4_120);
    assert_eq!(cost.currency_code, "USD");
    assert!(!cost.rate_id.is_set());
}

#[test]
fn explicit_zero_charge_is_recorded() {
    let Ok(Some(usage)) = session_token_usage(&reported(Some(5), Some(1), None, None, None, Some(0))) else {
        panic!("expected zero charge usage");
    };
    let Some(cost) = usage.cost.as_option() else {
        panic!("expected explicit zero cost");
    };
    assert_eq!(cost.amount_micros, 0);
    assert_eq!(cost.currency_code, "USD");
    assert!(!cost.rate_id.is_set());
}

#[test]
fn charge_only_usage_records_cost_without_token_counts() {
    let Ok(Some(usage)) = session_token_usage(&reported(None, None, None, None, None, Some(7))) else {
        panic!("expected charge-only usage");
    };
    assert_eq!(usage.input_tokens, None);
    assert_eq!(usage.output_tokens, None);
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.cache_read_tokens, None);
    assert_eq!(usage.reasoning_tokens, None);
    let Some(cost) = usage.cost.as_option() else {
        panic!("expected charge-only cost");
    };
    assert_eq!(cost.amount_micros, 7);
    assert_eq!(cost.currency_code, "USD");
}

#[test]
fn cache_and_reasoning_counters_copy_without_double_counting() {
    let Ok(Some(usage)) = session_token_usage(&reported(Some(14), Some(9), Some(7), Some(4), Some(3), Some(0))) else {
        panic!("expected counters and charge");
    };
    assert_eq!(usage.input_tokens, Some(14));
    assert_eq!(usage.output_tokens, Some(9));
    assert_eq!(usage.cache_read_tokens, Some(7));
    assert_eq!(usage.cache_creation_tokens, Some(4));
    assert_eq!(usage.reasoning_tokens, Some(3));
    let Some(cost) = usage.cost.as_option() else {
        panic!("expected cost beside counters");
    };
    assert_eq!(cost.amount_micros, 0);
}

#[test]
fn reported_cache_or_reasoning_alone_still_maps() {
    let Ok(Some(usage)) = session_token_usage(&reported(None, None, Some(2), Some(1), Some(5), None)) else {
        panic!("expected cache and reasoning usage");
    };
    assert_eq!(usage.input_tokens, None);
    assert_eq!(usage.output_tokens, None);
    assert_eq!(usage.cache_read_tokens, Some(2));
    assert_eq!(usage.cache_creation_tokens, Some(1));
    assert_eq!(usage.reasoning_tokens, Some(5));
    assert!(!usage.cost.is_set());
}

#[test]
fn charge_overflowing_i64_is_malformed() {
    let overflow = i64::MAX as u64 + 1;
    assert!(matches!(
        session_token_usage(&reported(Some(1), Some(1), None, None, None, Some(overflow))),
        Err(SessionError::MalformedWire)
    ));
    assert!(matches!(
        session_token_usage(&reported(None, None, None, None, None, Some(u64::MAX))),
        Err(SessionError::MalformedWire)
    ));
}

#[test]
fn contradictory_breakdowns_are_not_sealed() {
    for usage in [
        reported(Some(4), None, Some(3), Some(2), None, None),
        reported(Some(u64::MAX), None, Some(u64::MAX), Some(1), None, None),
        reported(None, Some(0), None, None, Some(1), None),
    ] {
        assert!(matches!(session_token_usage(&usage), Err(SessionError::MalformedWire)));
    }
}

#[test]
fn breakdowns_can_account_for_the_entire_total() {
    let usage = reported(Some(4), Some(2), Some(1), Some(3), Some(2), Some(i64::MAX as u64));
    let Ok(Some(mapped)) = session_token_usage(&usage) else {
        panic!("expected exact totals and maximum representable charge");
    };
    assert_eq!(mapped.input_tokens, Some(4));
    assert_eq!(mapped.output_tokens, Some(2));
    assert_eq!(mapped.cost.amount_micros, i64::MAX);
}
