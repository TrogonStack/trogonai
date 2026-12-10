use super::*;

#[test]
fn host_revision_advances_and_saturates() {
    assert_eq!(HostRevision::ZERO.get(), 0);
    assert_eq!(HostRevision::new(41).next().get(), 42);
    assert_eq!(HostRevision::new(u64::MAX).next().get(), u64::MAX);
}

#[test]
fn empty_epochs_and_snapshot_ids_are_rejected() {
    assert_eq!(StateEpoch::new(""), Err(ProjectionError::EmptyStateEpoch));
    assert_eq!(SnapshotId::new(""), Err(ProjectionError::EmptySnapshotId));
}
