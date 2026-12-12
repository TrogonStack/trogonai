//! The JetStream topology the Files service runs on (ADR#0108, sections 5 to
//! 7): the event stream, its snapshot bucket, the object bucket, the worker
//! consumer, the advisory stream with the sweeper's consumer, and the
//! sweeper's own buckets.

use std::time::Duration;

use async_nats::jetstream::consumer::IntoConsumerConfig as _;
use async_nats::jetstream::{self, consumer, kv, object_store, stream};
use trogon_decider_nats::{
    DuplicateWindow, DuplicateWindowExceedsMaxAgeError, EnsureBucketError, EnsureStreamError,
    InvalidDuplicateWindowError, apply_duplicate_window, ensure_bucket, ensure_stream,
};

use crate::constants::{
    ADVISORY_ACK_WAIT, ADVISORY_MAX_ACK_PENDING, ADVISORY_MAX_AGE, ADVISORY_MAX_DELIVER, EVENTS_DUPLICATE_WINDOW,
    FETCH_CAP, FILES_ADVISORY_STREAM, FILES_EVENT_SUBJECT_PREFIX, FILES_EVENTS_STREAM, FILES_LAST_DELIVERY_BUCKET,
    FILES_OBJECT_BUCKET, FILES_SNAPSHOT_BUCKET, FILES_SWEEP_BUCKET, FILES_SWEEPER_CONSUMER, FILES_WORKER_CONSUMER,
    IMMUTABLE_POLICY_FIELDS, OBJECT_STREAM_PREFIX,
};
use crate::redelivery::RedeliveryPolicy;

/// The handles every Files process opens.
#[derive(Clone)]
pub struct FilesTopology {
    pub events: stream::Stream,
    pub snapshots: kv::Store,
    pub objects: object_store::ObjectStore,
}

/// What the worker opens on top of [`FilesTopology`].
#[derive(Clone)]
pub struct WorkerTopology {
    pub consumer: consumer::PullConsumer,
    pub last_deliveries: kv::Store,
}

/// What the sweeper opens on top of [`FilesTopology`].
#[derive(Clone)]
pub struct SweeperTopology {
    pub advisories: consumer::PullConsumer,
    pub worker: consumer::PullConsumer,
    pub sweep: kv::Store,
    pub last_deliveries: kv::Store,
    /// The stream behind the object bucket, for chunks no object names.
    pub object_stream: stream::Stream,
}

/// Whether opening a durable consumer or a bucket may rewrite a policy that
/// drifted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsumerDrift {
    /// Fail: a running process never changes the topology under its peers.
    Refuse,
    /// Update the consumer to the expected policy, as provisioning does.
    Update,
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
    #[error("consumer '{consumer}' has {field} {actual}, the policy needs {expected}; provision again to update it")]
    ConsumerDrifted {
        consumer: &'static str,
        field: &'static str,
        expected: String,
        actual: String,
    },
    #[error("bucket '{bucket}' expires records after {max_age:?}; provision again to keep them until closure")]
    RecordsExpire { bucket: &'static str, max_age: Duration },
    #[error("failed to update bucket '{bucket}': {reason}")]
    BucketUpdate { bucket: &'static str, reason: String },
    #[error(
        "consumer '{consumer}' has {field} {actual}, the policy needs {expected}, and NATS cannot change {field} in \
         place; delete the consumer and provision again: the new consumer replays the event stream, and the worker \
         acks deliveries of attempts that already closed"
    )]
    ConsumerNeedsRecreate {
        consumer: &'static str,
        field: &'static str,
        expected: String,
        actual: String,
    },
    #[error(
        "events stream '{stream}' permits direct reads (allow_direct={allow_direct}, mirror_direct={mirror_direct}); \
         GetFileImport must read the stream leader at its current position"
    )]
    DirectReadsEnabled {
        stream: &'static str,
        allow_direct: bool,
        mirror_direct: bool,
    },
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
        // The query reads the stream at its current position through the
        // leader and an ordered replay. Direct gets and mirror direct reads
        // could answer from a replica behind the stream.
        allow_direct: false,
        mirror_direct: false,
        ..Default::default()
    };
    Ok(apply_duplicate_window(
        config,
        DuplicateWindow::try_new(EVENTS_DUPLICATE_WINDOW)?,
    )?)
}

/// Refuses an existing Files stream that would let a query read a replica.
///
/// `ensure_stream` checks the fields append correctness needs; a direct read
/// is a query-correctness field, so the Files topology checks it here. A
/// stream provisioned with `allow_direct` or `mirror_direct` could answer
/// from a replica behind the leader, which is exactly what the query's
/// current-position guarantee rules out.
fn ensure_leader_only_reads(events: &stream::Stream) -> Result<(), TopologyError> {
    let config = &events.cached_info().config;
    if config.allow_direct || config.mirror_direct {
        return Err(TopologyError::DirectReadsEnabled {
            stream: FILES_EVENTS_STREAM,
            allow_direct: config.allow_direct,
            mirror_direct: config.mirror_direct,
        });
    }
    Ok(())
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

/// The sweeper's advisory consumer. An advisory the Files module keeps
/// faulting on stops after [`ADVISORY_MAX_DELIVER`] deliveries; the last
/// delivery backstop still closes its attempt.
pub fn sweeper_consumer_config() -> consumer::pull::Config {
    consumer::pull::Config {
        durable_name: Some(FILES_SWEEPER_CONSUMER.to_owned()),
        deliver_policy: consumer::DeliverPolicy::All,
        ack_policy: consumer::AckPolicy::Explicit,
        ack_wait: ADVISORY_ACK_WAIT,
        max_deliver: ADVISORY_MAX_DELIVER,
        max_ack_pending: ADVISORY_MAX_ACK_PENDING,
        ..Default::default()
    }
}

/// The settings of a durable consumer that its readers depend on, compared
/// field by field so a drifted consumer names what drifted. The first
/// [`IMMUTABLE_POLICY_FIELDS`] cannot be updated in place, and come first so
/// a consumer that drifted in both kinds reports the one only recreating it
/// fixes.
fn policy_fields(config: &consumer::Config) -> [(&'static str, String); 8] {
    [
        ("deliver_policy", format!("{:?}", config.deliver_policy)),
        ("ack_policy", format!("{:?}", config.ack_policy)),
        ("filter_subject", config.filter_subject.clone()),
        ("ack_wait", format!("{:?}", config.ack_wait)),
        ("max_deliver", config.max_deliver.to_string()),
        ("max_ack_pending", config.max_ack_pending.to_string()),
        ("backoff", format!("{:?}", config.backoff)),
        ("headers_only", config.headers_only.to_string()),
    ]
}

/// The first policy field where the consumer's `actual` settings differ from
/// the `expected` policy.
pub fn consumer_drift(
    consumer: &'static str,
    expected: &consumer::pull::Config,
    actual: &consumer::Config,
) -> Result<(), TopologyError> {
    let expected = policy_fields(&expected.clone().into_consumer_config());
    let actual = policy_fields(actual);
    for (index, ((field, expected), (_, actual))) in expected.into_iter().zip(actual).enumerate() {
        if expected == actual {
            continue;
        }
        return Err(if index < IMMUTABLE_POLICY_FIELDS {
            TopologyError::ConsumerNeedsRecreate {
                consumer,
                field,
                expected,
                actual,
            }
        } else {
            TopologyError::ConsumerDrifted {
                consumer,
                field,
                expected,
                actual,
            }
        });
    }
    Ok(())
}

/// Opens a durable consumer, creating it when missing, and checks that an
/// existing one still runs `config`'s policy: `get_or_create_consumer` alone
/// reopens a consumer whatever its settings.
async fn open_consumer(
    stream: &stream::Stream,
    name: &'static str,
    config: consumer::pull::Config,
    drift: ConsumerDrift,
) -> Result<consumer::PullConsumer, TopologyError> {
    let failed = |reason: String| TopologyError::Consumer { consumer: name, reason };
    let opened: consumer::PullConsumer = stream
        .get_or_create_consumer(name, config.clone())
        .await
        .map_err(|error| failed(error.to_string()))?;
    match (consumer_drift(name, &config, &opened.cached_info().config), drift) {
        (Ok(()), _) => Ok(opened),
        (Err(error), ConsumerDrift::Refuse) => Err(error),
        (Err(error @ TopologyError::ConsumerNeedsRecreate { .. }), ConsumerDrift::Update) => Err(error),
        (Err(error), ConsumerDrift::Update) => {
            tracing::warn!(%error, "updating a drifted consumer");
            stream
                .update_consumer(config)
                .await
                .map_err(|error| failed(error.to_string()))
        }
    }
}

/// Last-delivery records never expire: a record is the only evidence of an
/// exhausted delivery when its advisory is lost, so it lives until the
/// sweeper closes the attempt or drops the record as stale.
fn last_delivery_bucket() -> kv::Config {
    kv::Config {
        bucket: FILES_LAST_DELIVERY_BUCKET.to_owned(),
        history: 1,
        ..Default::default()
    }
}

/// Opens the last-delivery bucket, and makes a bucket created with an age
/// limit keep its records.
async fn open_last_deliveries(js: &jetstream::Context, drift: ConsumerDrift) -> Result<kv::Store, TopologyError> {
    let store = ensure_bucket(js, last_delivery_bucket()).await?;
    let mut config = store.stream.cached_info().config.clone();
    if config.max_age.is_zero() {
        return Ok(store);
    }
    match drift {
        ConsumerDrift::Refuse => Err(TopologyError::RecordsExpire {
            bucket: FILES_LAST_DELIVERY_BUCKET,
            max_age: config.max_age,
        }),
        ConsumerDrift::Update => {
            tracing::warn!(max_age = ?config.max_age, "removing the last-delivery bucket's age limit");
            config.max_age = Duration::ZERO;
            js.update_stream(&config)
                .await
                .map_err(|error| TopologyError::BucketUpdate {
                    bucket: FILES_LAST_DELIVERY_BUCKET,
                    reason: error.to_string(),
                })?;
            Ok(store)
        }
    }
}

/// Opens the event stream, the snapshot bucket and the object bucket,
/// creating whatever is missing.
pub async fn open_files(js: &jetstream::Context) -> Result<FilesTopology, TopologyError> {
    let events = ensure_stream(js, events_stream_config()?).await?;
    ensure_leader_only_reads(&events)?;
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

/// Opens the worker's durable pull consumer and its last-delivery bucket.
pub async fn open_worker(
    js: &jetstream::Context,
    files: &FilesTopology,
    policy: &RedeliveryPolicy,
    drift: ConsumerDrift,
) -> Result<WorkerTopology, TopologyError> {
    let consumer = open_consumer(
        &files.events,
        FILES_WORKER_CONSUMER,
        worker_consumer_config(policy),
        drift,
    )
    .await?;
    let last_deliveries = open_last_deliveries(js, drift).await?;
    Ok(WorkerTopology {
        consumer,
        last_deliveries,
    })
}

/// Creates everything the Files service runs on.
pub async fn provision(js: &jetstream::Context, policy: &RedeliveryPolicy) -> Result<FilesTopology, TopologyError> {
    let files = open_files(js).await?;
    open_worker(js, &files, policy, ConsumerDrift::Update).await?;
    open_sweeper(js, &files, policy, ConsumerDrift::Update).await?;
    Ok(files)
}

/// Opens the advisory stream, the sweeper's consumer on it and the sweeper's
/// buckets. The worker consumer is only looked up, never created: the sweeper
/// reads its progress and must not stand in for a missing worker. Its policy
/// is still checked, since the backstop times deliveries by it.
pub async fn open_sweeper(
    js: &jetstream::Context,
    files: &FilesTopology,
    policy: &RedeliveryPolicy,
    drift: ConsumerDrift,
) -> Result<SweeperTopology, TopologyError> {
    let worker_failed = |reason: String| TopologyError::Consumer {
        consumer: FILES_WORKER_CONSUMER,
        reason,
    };
    let worker: consumer::PullConsumer = files
        .events
        .get_consumer(FILES_WORKER_CONSUMER)
        .await
        .map_err(|error| worker_failed(error.to_string()))?;
    consumer_drift(
        FILES_WORKER_CONSUMER,
        &worker_consumer_config(policy),
        &worker.cached_info().config,
    )?;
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
    let advisories = open_consumer(
        &advisory_stream,
        FILES_SWEEPER_CONSUMER,
        sweeper_consumer_config(),
        drift,
    )
    .await?;
    let sweep = ensure_bucket(
        js,
        kv::Config {
            bucket: FILES_SWEEP_BUCKET.to_owned(),
            history: 1,
            ..Default::default()
        },
    )
    .await?;
    let last_deliveries = open_last_deliveries(js, drift).await?;
    let object_stream = js
        .get_stream(format!("{OBJECT_STREAM_PREFIX}{FILES_OBJECT_BUCKET}"))
        .await
        .map_err(|error| TopologyError::Objects {
            bucket: FILES_OBJECT_BUCKET,
            reason: error.to_string(),
        })?;
    Ok(SweeperTopology {
        advisories,
        worker,
        sweep,
        last_deliveries,
        object_stream,
    })
}

#[cfg(test)]
mod tests;
