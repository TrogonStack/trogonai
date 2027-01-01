//! Event counts and repairs under the runtime's built-in snapshot policy.

use std::num::NonZeroU64;
use trogon_decider_runtime::SnapshotCadence;

#[test]
fn zero_disables_writes() {
    assert_eq!(SnapshotCadence::every_events(0), SnapshotCadence::Never);
    assert_eq!(
        SnapshotCadence::every_events(1),
        SnapshotCadence::EveryEvents(NonZeroU64::MIN)
    );
}

#[test]
fn never_reports_no_frequency_and_is_never_due() {
    assert_eq!(SnapshotCadence::Never.frequency(), None);
    assert!(!SnapshotCadence::Never.is_due(u64::MAX));
    assert!(!SnapshotCadence::Never.should_write(u64::MAX, true));
}

#[test]
fn every_events_is_due_once_the_frequency_is_reached() {
    let cadence = SnapshotCadence::every_events(3);

    assert_eq!(cadence.frequency(), NonZeroU64::new(3));
    assert!(!cadence.is_due(2));
    assert!(cadence.should_write(2, true));
    assert!(cadence.is_due(3));
    assert!(cadence.is_due(4));
}
