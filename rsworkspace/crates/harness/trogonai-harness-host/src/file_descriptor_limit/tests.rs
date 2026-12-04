use super::*;

#[test]
fn a_budget_keeps_both_ceilings_as_reported() {
    let budget = FileDescriptorBudget::new(256, 4096);

    assert_eq!(256, budget.current());
    assert_eq!(4096, budget.maximum());
}

#[test]
fn a_host_with_no_notion_of_a_ceiling_says_so_rather_than_reporting_one() {
    assert_eq!(
        Err(FileDescriptorLimitError::Unsupported),
        NoFileDescriptorLimit.budget()
    );
    assert_eq!(
        Err(FileDescriptorLimitError::Unsupported),
        NoFileDescriptorLimit.raise_to(1024)
    );
}
