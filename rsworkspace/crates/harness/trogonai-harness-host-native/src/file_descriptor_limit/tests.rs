use super::*;

#[test]
fn a_machine_with_a_ceiling_answers_its_own() {
    let budget = NativeFileDescriptorLimit.budget();
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        let budget = budget.expect("a machine with a descriptor ceiling");
        assert!(budget.current() > 0);
    } else {
        assert_eq!(budget, Err(FileDescriptorLimitError::Unsupported));
    }
}

#[test]
fn raising_to_the_ceiling_already_in_force_changes_nothing_and_is_accepted() {
    let Ok(budget) = NativeFileDescriptorLimit.budget() else {
        return;
    };

    NativeFileDescriptorLimit
        .raise_to(budget.current())
        .expect("the ceiling already in force");

    assert_eq!(
        budget.current(),
        NativeFileDescriptorLimit
            .budget()
            .expect("a machine with a descriptor ceiling")
            .current()
    );
}
