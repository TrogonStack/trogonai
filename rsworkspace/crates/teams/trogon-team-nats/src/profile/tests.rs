use std::num::NonZeroU32;
use std::time::Duration;

use async_nats::jetstream::stream;
use trogonai_proto::teams::TenantId;

use super::{validate_history, validate_snapshots};
use crate::{TeamStoreConfig, TeamStoreError};

fn config() -> Result<TeamStoreConfig, TeamStoreError> {
    TeamStoreConfig::new(TenantId { value: "a".into() }, NonZeroU32::MAX)
}

#[test]
fn history_rejects_eviction_mutation_and_broader_routes() -> Result<(), TeamStoreError> {
    let required = config()?.stream_config();
    validate_history(&required, &required)?;
    let mut actual = required.clone();
    actual.discard = stream::DiscardPolicy::Old;
    assert!(matches!(
        validate_history(&required, &actual),
        Err(TeamStoreError::History(_))
    ));
    let mut actual = required.clone();
    actual.deny_purge = false;
    assert!(matches!(
        validate_history(&required, &actual),
        Err(TeamStoreError::History(_))
    ));
    let mut actual = required.clone();
    actual.no_ack = true;
    assert!(matches!(
        validate_history(&required, &actual),
        Err(TeamStoreError::History(_))
    ));
    let mut actual = required.clone();
    actual.subject_transform = Some(stream::SubjectTransform {
        source: ">".into(),
        destination: "foreign.>".into(),
    });
    assert!(matches!(
        validate_history(&required, &actual),
        Err(TeamStoreError::History(_))
    ));
    let mut actual = required.clone();
    actual.subjects.push("elsewhere.>".to_owned());
    assert!(matches!(
        validate_history(&required, &actual),
        Err(TeamStoreError::StreamMismatch)
    ));
    Ok(())
}

#[test]
fn snapshot_bucket_rejects_expiration_and_foreign_subjects() -> Result<(), TeamStoreError> {
    let required = config()?.snapshot_config();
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
    validate_snapshots(&required, &actual)?;
    actual.max_age = Duration::from_secs(1);
    assert!(matches!(
        validate_snapshots(&required, &actual),
        Err(TeamStoreError::SnapshotMismatch)
    ));
    actual.max_age = Duration::ZERO;
    actual.subjects.push("$KV.foreign.>".to_owned());
    assert!(matches!(
        validate_snapshots(&required, &actual),
        Err(TeamStoreError::SnapshotMismatch)
    ));
    Ok(())
}
