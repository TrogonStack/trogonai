//! The JetStream topology the Files service runs on (ADR#0108, sections 5 to
//! 7): the event stream, its snapshot bucket, the object bucket, the worker
//! consumer, the advisory stream with the sweeper's consumer, and the
//! sweeper's own buckets.

use std::time::Duration;

use async_nats::jetstream::{self, consumer, kv, object_store, stream};
use trogon_decider_nats::{
    DuplicateWindow, DuplicateWindowExceedsMaxAgeError, EnsureBucketError, EnsureStreamError,
    InvalidDuplicateWindowError, apply_duplicate_window, ensure_bucket, ensure_stream,
};

use crate::constants::{
    FETCH_CAP, FILES_ADVISORY_STREAM, FILES_EVENT_SUBJECT_PREFIX, FILES_EVENTS_STREAM, FILES_OBJECT_BUCKET,
    FILES_SNAPSHOT_BUCKET, FILES_SWEEP_BUCKET, FILES_SWEEPER_CONSUMER, FILES_UNSTARTED_BUCKET, FILES_WORKER_CONSUMER,
    UNSTARTED_OBSERVATION_BUDGETS,
};
use crate::redelivery::RedeliveryPolicy;

/// How long JetStream remembers a command's message ids, so a redelivered
/// command appends nothing twice.
pub const EVENTS_DUPLICATE_WINDOW: Duration = Duration::from_secs(15 * 60);

/// How long a max-deliveries advisory waits for the sweeper.
pub const ADVISORY_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The handles every Files process opens.
#[derive(Clone)]
pub struct FilesTopology {
    pub events: stream::Stream,
    pub snapshots: kv::Store,
    pub objects: object_store::ObjectStore,
}

/// What the sweeper opens on top of [`FilesTopology`].
#[derive(Clone)]
pub struct SweeperTopology {
    pub advisories: consumer::PullConsumer,
    pub worker: consumer::PullConsumer,
    pub sweep: kv::Store,
    pub unstarted: kv::Store,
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
    #[error("failed to open object bucket '{bucket}': {reason}")]
    Objects { bucket: &'static str, reason: String },
    #[error("failed to open consumer '{consumer}': {reason}")]
    Consumer { consumer: &'static str, reason: String },
}

/// The subject JetStream publishes a worker consumer's max-deliveries
/// advisories on.
pub fn max_deliveries_advisory_subject() -> String {
    format!("$JS.EVENT.ADVISORY.CONSUMER.MAX_DELIVERIES.{FILES_EVENTS_STREAM}.{FILES_WORKER_CONSUMER}")
}

pub fn events_stream_config() -> Result<stream::Config, TopologyError> {
    let config = stream::Config {
        name: FILES_EVENTS_STREAM.to_owned(),
        subjects: vec![format!("{FILES_EVENT_SUBJECT_PREFIX}.>")],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    };
    Ok(apply_duplicate_window(
        config,
        DuplicateWindow::try_new(EVENTS_DUPLICATE_WINDOW)?,
    )?)
}

pub fn worker_consumer_config(policy: &RedeliveryPolicy) -> consumer::pull::Config {
    consumer::pull::Config {
        durable_name: Some(FILES_WORKER_CONSUMER.to_owned()),
        filter_subject: format!("{FILES_EVENT_SUBJECT_PREFIX}.>"),
        deliver_policy: consumer::DeliverPolicy::All,
        ack_policy: consumer::AckPolicy::Explicit,
        ack_wait: policy.ack_wait(),
        max_deliver: i64::from(policy.max_deliver().get()),
        max_ack_pending: i64::try_from(FETCH_CAP).unwrap_or(i64::MAX),
        ..Default::default()
    }
}

pub fn sweeper_consumer_config() -> consumer::pull::Config {
    consumer::pull::Config {
        durable_name: Some(FILES_SWEEPER_CONSUMER.to_owned()),
        deliver_policy: consumer::DeliverPolicy::All,
        ack_policy: consumer::AckPolicy::Explicit,
        ..Default::default()
    }
}

/// Opens the event stream, the snapshot bucket and the object bucket,
/// creating whatever is missing.
pub async fn open_files(js: &jetstream::Context) -> Result<FilesTopology, TopologyError> {
    let events = ensure_stream(js, events_stream_config()?).await?;
    let snapshots = ensure_bucket(
        js,
        kv::Config {
            bucket: FILES_SNAPSHOT_BUCKET.to_owned(),
            history: 1,
            ..Default::default()
        },
    )
    .await?;
    let objects = match js.get_object_store(FILES_OBJECT_BUCKET).await {
        Ok(objects) => objects,
        Err(_) => js
            .create_object_store(object_store::Config {
                bucket: FILES_OBJECT_BUCKET.to_owned(),
                ..Default::default()
            })
            .await
            .map_err(|error| TopologyError::Objects {
                bucket: FILES_OBJECT_BUCKET,
                reason: error.to_string(),
            })?,
    };
    Ok(FilesTopology {
        events,
        snapshots,
        objects,
    })
}

/// Opens the worker's durable pull consumer.
pub async fn open_worker_consumer(
    files: &FilesTopology,
    policy: &RedeliveryPolicy,
) -> Result<consumer::PullConsumer, TopologyError> {
    files
        .events
        .get_or_create_consumer(FILES_WORKER_CONSUMER, worker_consumer_config(policy))
        .await
        .map_err(|error| TopologyError::Consumer {
            consumer: FILES_WORKER_CONSUMER,
            reason: error.to_string(),
        })
}

/// Creates everything the Files service runs on.
pub async fn provision(js: &jetstream::Context, policy: &RedeliveryPolicy) -> Result<FilesTopology, TopologyError> {
    let files = open_files(js).await?;
    open_worker_consumer(&files, policy).await?;
    open_sweeper(js, &files, policy).await?;
    Ok(files)
}

/// Opens the advisory stream, the sweeper's consumer on it and the sweeper's
/// buckets. The worker consumer is only looked up, never created: the sweeper
/// reads its progress and must not stand in for a missing worker.
pub async fn open_sweeper(
    js: &jetstream::Context,
    files: &FilesTopology,
    policy: &RedeliveryPolicy,
) -> Result<SweeperTopology, TopologyError> {
    let worker = files
        .events
        .get_consumer(FILES_WORKER_CONSUMER)
        .await
        .map_err(|error| TopologyError::Consumer {
            consumer: FILES_WORKER_CONSUMER,
            reason: error.to_string(),
        })?;
    let advisory_stream = ensure_stream(
        js,
        stream::Config {
            name: FILES_ADVISORY_STREAM.to_owned(),
            subjects: vec![max_deliveries_advisory_subject()],
            max_age: ADVISORY_MAX_AGE,
            ..Default::default()
        },
    )
    .await?;
    let advisories = advisory_stream
        .get_or_create_consumer(FILES_SWEEPER_CONSUMER, sweeper_consumer_config())
        .await
        .map_err(|error| TopologyError::Consumer {
            consumer: FILES_SWEEPER_CONSUMER,
            reason: error.to_string(),
        })?;
    let sweep = ensure_bucket(
        js,
        kv::Config {
            bucket: FILES_SWEEP_BUCKET.to_owned(),
            history: 1,
            ..Default::default()
        },
    )
    .await?;
    let unstarted = ensure_bucket(
        js,
        kv::Config {
            bucket: FILES_UNSTARTED_BUCKET.to_owned(),
            history: 1,
            max_age: policy
                .budget()
                .as_duration()
                .saturating_mul(UNSTARTED_OBSERVATION_BUDGETS),
            ..Default::default()
        },
    )
    .await?;
    Ok(SweeperTopology {
        advisories,
        worker,
        sweep,
        unstarted,
    })
}
