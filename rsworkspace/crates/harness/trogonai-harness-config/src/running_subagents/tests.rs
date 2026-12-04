use super::*;

#[test]
fn a_root_nobody_capped_runs_eight_children_at_once() {
    let cap = MaxRunningSubagents::default();
    assert_eq!(cap.count(), 8);
    assert!(cap.admits_another(7));
    assert!(!cap.admits_another(8));
}

#[test]
fn a_cap_of_zero_admits_any_number_of_running_children() {
    let cap = MaxRunningSubagents::from_count(0);
    assert_eq!(cap, MaxRunningSubagents::Unbounded);
    assert_eq!(cap.count(), 0);
    assert!(cap.admits_another(usize::MAX - 1));
}
