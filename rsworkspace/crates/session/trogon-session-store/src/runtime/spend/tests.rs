#![allow(clippy::unwrap_used)]

use super::*;

fn usage(cost: Option<(i64, &str)>, completeness: Option<wire::UsageCompleteness>) -> wire::TokenUsage {
    let mut usage = wire::TokenUsage::default();
    if let Some((micros, currency)) = cost {
        let recorded = usage.cost.get_or_insert_default();
        recorded.amount_micros = micros;
        recorded.currency_code = currency.into();
    }
    if let Some(value) = completeness {
        usage.completeness = Some(value.into());
    }
    usage
}

fn fold(samples: &[Option<&wire::TokenUsage>]) -> SessionSpend {
    let mut spend = SessionSpend {
        position: StreamPosition::try_new(1).unwrap(),
        totals_micros: BTreeMap::new(),
        unpriced_count: 0,
        partial_count: 0,
        anomaly_count: 0,
        unresolved_count: 0,
    };
    for sample in samples {
        spend.observe(*sample).unwrap();
    }
    spend
}

#[test]
fn unset_completeness_sums_final_amounts_including_explicit_zero() {
    let priced = usage(Some((1_500, "USD")), None);
    let zero = usage(Some((0, "USD")), Some(wire::UsageCompleteness::Final));
    let spend = fold(&[Some(&priced), Some(&zero)]);
    assert_eq!(spend.totals_micros().get("USD"), Some(&1_500));
    assert_eq!(spend.unpriced_count(), 0);
    assert_eq!(spend.partial_count(), 0);
    assert_eq!(spend.anomaly_count(), 0);
}

#[test]
fn missing_cost_is_unpriced_and_never_treated_as_zero() {
    let tokens_only = usage(None, None);
    let spend = fold(&[Some(&tokens_only), None]);
    assert!(spend.totals_micros().is_empty());
    assert_eq!(spend.unpriced_count(), 2);
    assert_eq!(spend.partial_count(), 0);
    assert_eq!(spend.anomaly_count(), 0);
}

#[test]
fn partial_readings_are_counted_separately_and_never_summed() {
    let partial = usage(Some((9_999, "USD")), Some(wire::UsageCompleteness::Partial));
    let final_amount = usage(Some((100, "EUR")), Some(wire::UsageCompleteness::Final));
    let spend = fold(&[Some(&partial), Some(&final_amount)]);
    assert_eq!(spend.totals_micros().get("EUR"), Some(&100));
    assert!(!spend.totals_micros().contains_key("USD"));
    assert_eq!(spend.partial_count(), 1);
    assert_eq!(spend.unpriced_count(), 0);
    assert_eq!(spend.anomaly_count(), 0);
}

#[test]
fn explicit_unspecified_unknown_or_invalid_currency_fail_closed() {
    let unspecified = usage(Some((10, "USD")), Some(wire::UsageCompleteness::Unspecified));
    let unknown = {
        let mut value = usage(Some((10, "USD")), None);
        value.completeness = Some(buffa::EnumValue::from(99i32));
        value
    };
    let bad_currency = usage(Some((10, "usd")), Some(wire::UsageCompleteness::Final));
    let empty_currency = usage(Some((10, "")), Some(wire::UsageCompleteness::Final));
    for invalid in [unspecified, unknown, bad_currency, empty_currency] {
        let mut spend = fold(&[]);
        assert!(matches!(
            spend.observe(Some(&invalid)),
            Err(SessionError::MalformedWire)
        ));
        assert!(spend.totals_micros().is_empty());
    }
}

#[test]
fn currencies_accumulate_independently_without_floats() {
    let usd = usage(Some((7, "USD")), None);
    let eur = usage(Some((-3, "EUR")), None);
    let more_usd = usage(Some((3, "USD")), None);
    let spend = fold(&[Some(&usd), Some(&eur), Some(&more_usd)]);
    assert_eq!(spend.totals_micros().get("USD"), Some(&10));
    assert_eq!(spend.totals_micros().get("EUR"), Some(&-3));
}

#[test]
fn aggregate_exceeds_the_single_charge_range() {
    let charge = usage(Some((i64::MAX, "USD")), None);
    let spend = fold(&[Some(&charge), Some(&charge)]);
    assert_eq!(spend.totals_micros()["USD"], 2 * i128::from(i64::MAX));
}
