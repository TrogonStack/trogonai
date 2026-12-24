use super::*;

#[test]
fn the_estimate_survives_every_split_point() {
    let text = "split \u{4f60}\u{597d} inside words";

    let mut whole = StreamingEstimator::new();
    whole.consume(text);
    let expected = whole.estimate();

    for split in 0..=text.len() {
        let mut fragmented = StreamingEstimator::new();
        fragmented.consume_bytes(&text.as_bytes()[..split]);
        fragmented.consume_bytes(&text.as_bytes()[split..]);
        assert_eq!(fragmented.estimate(), expected, "split at {split}");
    }
}

#[test]
fn an_estimate_never_claims_to_be_exact() {
    let mut estimator = StreamingEstimator::new();
    estimator.consume("four");
    assert_eq!(estimator.estimate(), TokenCount::Estimated(1));
    assert!(!estimator.estimate().is_exact());
}

#[test]
fn a_partial_span_still_counts_as_a_token() {
    let mut estimator = StreamingEstimator::new();
    estimator.consume("a");
    assert_eq!(estimator.estimate(), TokenCount::Estimated(1));
}
