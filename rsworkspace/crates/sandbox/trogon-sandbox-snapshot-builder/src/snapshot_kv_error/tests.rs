use async_nats::jetstream::kv::{
    CreateError, CreateErrorKind, EntryError, EntryErrorKind, UpdateError, UpdateErrorKind,
};

use super::SnapshotKvError;

#[test]
fn an_unreachable_bucket_is_retried_but_a_refused_key_or_record_is_not() {
    assert!(SnapshotKvError::Entry(EntryError::new(EntryErrorKind::Other)).is_transient());
    assert!(SnapshotKvError::Update(UpdateError::new(UpdateErrorKind::TimedOut)).is_transient());
    assert!(SnapshotKvError::RetriesExhausted.is_transient());
    assert!(!SnapshotKvError::Entry(EntryError::new(EntryErrorKind::InvalidKey)).is_transient());
    assert!(!SnapshotKvError::Create(CreateError::new(CreateErrorKind::InvalidKey)).is_transient());
    assert!(!SnapshotKvError::ConflictingMetadata.is_transient());
}
