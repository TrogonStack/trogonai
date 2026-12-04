use super::*;

#[test]
fn a_positive_number_of_seconds_is_a_budget() -> Result<(), ShapeBudgetError> {
    assert_eq!("600".parse::<ShapeBudget>()?.seconds(), 600.0);
    Ok(())
}

#[test]
fn zero_negative_and_fractional_budgets_are_refused() {
    for text in ["0", "-5", "1.5", "ten"] {
        assert_eq!(
            text.parse::<ShapeBudget>().err(),
            Some(ShapeBudgetError(text.to_owned()))
        );
    }
}
