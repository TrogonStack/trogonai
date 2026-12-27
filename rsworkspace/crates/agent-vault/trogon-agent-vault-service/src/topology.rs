//! The JetStream topology the service runs on: the event stream, the snapshot
//! bucket, the profile bucket and the projection bucket.

use async_nats::jetstream::{self, kv, stream};
use trogon_decider_nats::{
    DuplicateWindow, DuplicateWindowExceedsMaxAgeError, EnsureBucketError, EnsureStreamError,
    InvalidDuplicateWindowError, apply_duplicate_window, ensure_bucket, ensure_stream,
};

use crate::constants::{
    EVENTS_DUPLICATE_WINDOW, EVENTS_STREAM, EVENTS_SUBJECTS, PROFILE_BUCKET, PROJECTION_BUCKET, SNAPSHOT_BUCKET,
};

/// The handles every Agent Vault process opens.
#[derive(Clone)]
pub struct AgentVaultTopology {
    pub events: stream::Stream,
    pub snapshots: kv::Store,
    pub profiles: kv::Store,
    pub projection: kv::Store,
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

/// Creates what is missing and checks what exists. Provisioning and serving
/// both call this.
pub async fn open(js: &jetstream::Context) -> Result<AgentVaultTopology, TopologyError> {
    let events = ensure_stream(js, events_stream_config()?).await?;
    let snapshots = ensure_bucket(
        js,
        kv::Config {
            bucket: SNAPSHOT_BUCKET.to_owned(),
            history: 1,
            ..Default::default()
        },
    )
    .await?;
    let profiles = ensure_bucket(
        js,
        kv::Config {
            bucket: PROFILE_BUCKET.to_owned(),
            history: 1,
            ..Default::default()
        },
    )
    .await?;
    let projection = ensure_bucket(
        js,
        kv::Config {
            bucket: PROJECTION_BUCKET.to_owned(),
            history: 1,
            ..Default::default()
        },
    )
    .await?;
    Ok(AgentVaultTopology {
        events,
        snapshots,
        profiles,
        projection,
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
