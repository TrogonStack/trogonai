use super::*;

#[test]
fn a_negative_or_infinite_amount_is_not_a_cost() {
    assert_eq!(GenerationCost::new(-1.0), None);
    assert_eq!(GenerationCost::new(f64::INFINITY), None);
    assert_eq!(GenerationCost::new(f64::NAN), None);
    assert_eq!(GenerationCost::new(0.0), Some(GenerationCost::FREE));
}

#[test]
fn cached_tokens_count_toward_the_input_total() {
    let tokens = GenerationTokens::new(11, 4, 15513, 0, Some(3)).expect("in range");
    assert_eq!(tokens.input(), 15524);
    assert_eq!(tokens.output(), 7);
}

#[test]
fn a_total_that_would_not_fit_is_refused_rather_than_wrapped() {
    assert_eq!(GenerationTokens::new(u64::MAX, 0, 1, 0, None), None);
    assert_eq!(GenerationTokens::new(0, u64::MAX, 0, 0, Some(1)), None);
}

#[test]
fn a_gateway_that_said_nothing_about_reasoning_is_told_apart_from_zero() {
    let silent = GenerationTokens::new(1, 2, 0, 0, None).expect("in range");
    let reported = GenerationTokens::new(1, 2, 0, 0, Some(0)).expect("in range");
    assert_eq!(silent.reasoning(), None);
    assert_eq!(reported.reasoning(), Some(0));
    assert_eq!(silent.output(), reported.output());
}
