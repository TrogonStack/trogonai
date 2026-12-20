//! The JetStream topology: the event stream, the decider snapshot bucket, the
//! projector checkpoint bucket and the membership bucket the vault reads.
//! This service is the bucket's only creator; the vault never creates it.

use async_nats::jetstream::{self, kv, stream};
use trogon_decider_nats::{
    DuplicateWindow, DuplicateWindowExceedsMaxAgeError, EnsureBucketError, EnsureStreamError,
    InvalidDuplicateWindowError, apply_duplicate_window, ensure_bucket, ensure_stream,
};

use crate::constants::{
    EVENTS_DUPLICATE_WINDOW, EVENTS_STREAM, EVENTS_SUBJECTS, PROJECT_MEMBERSHIP_BUCKET, PROJECTOR_CHECKPOINT_BUCKET,
    SNAPSHOT_BUCKET,
};

#[derive(Clone)]
pub struct MembershipTopology {
    pub events: stream::Stream,
    pub snapshots: kv::Store,
    pub checkpoints: kv::Store,
    pub memberships: kv::Store,
}

#[derive(Debug, thiserror::Error)]
pub enum TopologyError {
    #[error(transparent)]
    Stream(#[from] EnsureStreamError),
    #[error(transparent)]
    Bucket(#[from] EnsureBucketError),
    #[error(transparent)]
    DuplicateWindow(#[from] InvalidDuplicateWindowError),
    #[error(transparent)]
    DuplicateWindowAge(#[from] DuplicateWindowExceedsMaxAgeError),
}

pub fn events_stream_config() -> Result<stream::Config, TopologyError> {
    let config = stream::Config {
        name: EVENTS_STREAM.to_owned(),
        subjects: vec![EVENTS_SUBJECTS.to_owned()],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        // Reads must see the leader's current position.
        allow_direct: false,
        mirror_direct: false,
        ..Default::default()
    };
    Ok(apply_duplicate_window(
        config,
        DuplicateWindow::try_new(EVENTS_DUPLICATE_WINDOW)?,
    )?)
}

/// Creates what is missing and checks what exists.
pub async fn open(js: &jetstream::Context) -> Result<MembershipTopology, TopologyError> {
    let events = ensure_stream(js, events_stream_config()?).await?;
    let bucket = |name: &str, history: i64| kv::Config {
        bucket: name.to_owned(),
        history,
        ..Default::default()
    };
    let snapshots = ensure_bucket(js, bucket(SNAPSHOT_BUCKET, 1)).await?;
    let checkpoints = ensure_bucket(js, bucket(PROJECTOR_CHECKPOINT_BUCKET, 1)).await?;
    // History above one keeps a revoke visible as a delete marker next to the
    // earlier grant, which is what an audit of the bucket wants to see.
    let memberships = ensure_bucket(js, bucket(PROJECT_MEMBERSHIP_BUCKET, 5)).await?;
    Ok(MembershipTopology {
        events,
        snapshots,
        checkpoints,
        memberships,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_events_stream_refuses_deletes_and_purges() {
        let config = events_stream_config().unwrap();
        assert_eq!(config.name, EVENTS_STREAM);
        assert_eq!(config.subjects, vec![EVENTS_SUBJECTS.to_owned()]);
        assert!(config.deny_delete && config.deny_purge && config.allow_atomic_publish);
        assert!(!config.allow_direct);
    }
}
