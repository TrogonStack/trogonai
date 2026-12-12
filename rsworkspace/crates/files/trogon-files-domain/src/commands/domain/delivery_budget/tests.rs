use super::*;

fn secs(value: u64) -> Duration {
    Duration::from_secs(value)
}

fn deliveries(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).unwrap()
}

#[test]
fn sums_backoffs_deliveries_and_margin() {
    let budget = DeliveryBudget::derive(&[secs(1), secs(5), secs(30)], deliveries(4), secs(60), secs(10)).unwrap();
    assert_eq!(budget.as_duration(), secs(1 + 5 + 30 + 4 * 60 + 10));
}

#[test]
fn repeats_the_last_backoff_for_extra_redeliveries() {
    let budget = DeliveryBudget::derive(&[secs(2), secs(7)], deliveries(5), secs(30), secs(0)).unwrap();
    assert_eq!(budget.as_duration(), secs(2 + 7 + 7 + 7 + 5 * 30));
}

#[test]
fn ignores_backoffs_past_the_last_redelivery() {
    let budget = DeliveryBudget::derive(&[secs(2), secs(7), secs(100)], deliveries(2), secs(30), secs(0)).unwrap();
    assert_eq!(budget.as_duration(), secs(2 + 2 * 30));
}

#[test]
fn no_backoffs_means_immediate_redelivery() {
    let budget = DeliveryBudget::derive(&[], deliveries(3), secs(30), secs(5)).unwrap();
    assert_eq!(budget.as_duration(), secs(3 * 30 + 5));
}

#[test]
fn refuses_zero_ack_wait_zero_budget_and_overflow() {
    assert_eq!(
        DeliveryBudget::derive(&[], deliveries(1), Duration::ZERO, secs(1)),
        Err(DeliveryBudgetError::ZeroAckWait)
    );
    assert_eq!(DeliveryBudget::new(Duration::ZERO), Err(DeliveryBudgetError::Zero));
    assert_eq!(
        DeliveryBudget::derive(&[Duration::MAX], deliveries(3), secs(1), secs(0)),
        Err(DeliveryBudgetError::Overflow)
    );
}

#[test]
fn deadline_adds_the_budget_to_the_start() {
    let started_at = DateTime::from_timestamp(1_000, 0).unwrap();
    let deadline = DeliveryBudget::new(secs(90))
        .unwrap()
        .deadline_from(started_at)
        .unwrap();
    assert_eq!(deadline, DateTime::from_timestamp(1_090, 0).unwrap());
}

#[test]
fn caps_the_budget() {
    assert_eq!(
        DeliveryBudget::new(MAX_DELIVERY_BUDGET).map(DeliveryBudget::as_duration),
        Ok(MAX_DELIVERY_BUDGET)
    );
    let over = MAX_DELIVERY_BUDGET + secs(1);
    let refused = Err(DeliveryBudgetError::ExceedsMax {
        budget: over,
        max: MAX_DELIVERY_BUDGET,
    });
    assert_eq!(DeliveryBudget::new(over), refused);
    assert_eq!(DeliveryBudget::derive(&[], deliveries(1), over, secs(0)), refused);
}
