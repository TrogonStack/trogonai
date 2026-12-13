use super::*;

/// How many searches of one kind run at once under a soft limit of `soft`.
fn at_once(soft: u64, keeps_matched_files: bool) -> u32 {
    let room = descriptors_for_searches(Ok(FileDescriptorBudget::new(soft, u64::MAX)));
    room / search_cost(room, keeps_matched_files)
}

#[test]
fn a_low_descriptor_limit_still_admits_a_full_read_group_of_walks() {
    assert_eq!(at_once(256, false), 12);
}

#[test]
fn a_grep_that_keeps_its_files_open_runs_alone_under_a_low_limit() {
    assert_eq!(at_once(256, true), 1);
    assert_eq!(at_once(1024, true), 1);
    assert_eq!(at_once(0, true), 1);
    assert_eq!(at_once(0, false), 1);
}

#[test]
fn a_high_or_unknown_limit_admits_the_largest_read_group() {
    assert_eq!(at_once(1_048_576, true), 64);
    assert_eq!(
        at_once(u64::MAX, false),
        64 * DESCRIPTORS_PER_KEEPING_GREP / DESCRIPTORS_PER_WALK
    );
    let room = descriptors_for_searches(Err(FileDescriptorLimitError::Unsupported));
    assert_eq!(room / search_cost(room, true), 64);
}

#[test]
fn a_low_soft_limit_is_raised_towards_the_hard_limit() {
    assert_eq!(
        raised_soft_limit(FileDescriptorBudget::new(256, u64::MAX)),
        Some(WANTED_SOFT_LIMIT)
    );
    assert_eq!(raised_soft_limit(FileDescriptorBudget::new(256, 4096)), Some(4096));
}

#[test]
fn a_soft_limit_is_never_lowered_or_raised_past_the_hard_limit() {
    assert_eq!(raised_soft_limit(FileDescriptorBudget::new(256, 256)), None);
    assert_eq!(raised_soft_limit(FileDescriptorBudget::new(65_536, u64::MAX)), None);
    assert_eq!(raised_soft_limit(FileDescriptorBudget::new(512, 128)), None);
}
