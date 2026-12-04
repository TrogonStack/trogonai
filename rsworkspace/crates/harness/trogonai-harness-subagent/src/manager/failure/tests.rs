use super::{Failure, FailureCode};

#[test]
fn a_mutation_is_retried_only_on_the_four_races() {
    for code in [
        FailureCode::ControlLockBusy,
        FailureCode::GraphChanged,
        FailureCode::ControlCommitIndeterminate,
        FailureCode::StaleGeneration,
    ] {
        assert!(Failure::execute(code).retryable, "{}", code.label());
    }
    for code in [
        FailureCode::ControlNotFound,
        FailureCode::OperationConflict,
        FailureCode::StoreFailure,
        FailureCode::ControlLockUnsupported,
    ] {
        assert!(!Failure::execute(code).retryable, "{}", code.label());
    }
}

#[test]
fn a_snapshot_is_retried_only_when_the_tree_moved() {
    assert!(Failure::snapshot(FailureCode::GraphChanged).retryable);
    for code in [
        FailureCode::ControlLockBusy,
        FailureCode::ControlCommitIndeterminate,
        FailureCode::StaleGeneration,
        FailureCode::StoreFailure,
    ] {
        assert!(!Failure::snapshot(code).retryable, "{}", code.label());
    }
}
