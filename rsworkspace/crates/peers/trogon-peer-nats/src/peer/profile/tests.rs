#![allow(clippy::expect_used)]
use std::time::Duration;

use async_nats::jetstream::stream;

use super::{validate_history, validate_snapshots};
use crate::PeerTenant;
use crate::peer::{PeerStorageBudget, PeerStoreConfig, PeerStoreError};

fn config() -> PeerStoreConfig {
    PeerStoreConfig::new(
        PeerTenant::new("a").expect("tenant"),
        PeerStorageBudget::new(65_536).expect("budget"),
    )
}

#[test]
fn history_rejects_eviction_mutation_and_broader_routes() {
    let required = config().stream_config();
    validate_history(&required, &required).expect("canonical history");
    let mut actual = required.clone();
    actual.discard = stream::DiscardPolicy::Old;
    assert!(matches!(
        validate_history(&required, &actual),
        Err(PeerStoreError::History(_))
    ));
    let mut actual = required.clone();
    actual.deny_purge = false;
    assert!(matches!(
        validate_history(&required, &actual),
        Err(PeerStoreError::History(_))
    ));
    let mut actual = required.clone();
    actual.no_ack = true;
    assert!(matches!(
        validate_history(&required, &actual),
        Err(PeerStoreError::History(_))
    ));
    let mut actual = required.clone();
    actual.subject_transform = Some(stream::SubjectTransform {
        source: ">".into(),
        destination: "foreign.>".into(),
    });
    assert!(matches!(
        validate_history(&required, &actual),
        Err(PeerStoreError::History(_))
    ));
    let mut actual = required.clone();
    actual.subjects.push("elsewhere.>".to_owned());
    assert!(matches!(
        validate_history(&required, &actual),
        Err(PeerStoreError::StreamMismatch)
    ));
}

#[test]
fn snapshot_bucket_rejects_expiration_and_foreign_subjects() {
    let required = config().snapshot_config();
    let mut actual = stream::Config {
        name: format!("KV_{}", required.bucket),
        subjects: vec![format!("$KV.{}.>", required.bucket)],
        storage: required.storage,
        max_messages_per_subject: required.history,
        max_bytes: required.max_bytes,
        max_message_size: required.max_value_size,
        discard: stream::DiscardPolicy::New,
        ..Default::default()
    };
    validate_snapshots(&required, &actual).expect("canonical snapshots");
    actual.max_age = Duration::from_secs(1);
    assert!(matches!(
        validate_snapshots(&required, &actual),
        Err(PeerStoreError::SnapshotMismatch)
    ));
    actual.max_age = Duration::ZERO;
    actual.subjects.push("$KV.foreign.>".to_owned());
    assert!(matches!(
        validate_snapshots(&required, &actual),
        Err(PeerStoreError::SnapshotMismatch)
    ));
}
