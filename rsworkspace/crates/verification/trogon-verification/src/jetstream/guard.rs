use super::constants::{FILTER_HEADER, PROBE, PROBE_PREFIX};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    self, ErrorCode,
    context::{PublishError, PublishErrorKind},
    message::PublishMessage,
    stream::{Config, DiscardPolicy, StorageType},
};
use uuid::Uuid;

use crate::AppendError;

pub(super) async fn verify(js: &jetstream::Context, replicas: usize, provision: bool) -> Result<()> {
    let subjects = vec![format!("{PROBE_PREFIX}.*.*.*")];
    let stream = if provision {
        js.get_or_create_stream(Config {
            name: PROBE.into(),
            subjects: subjects.clone(),
            // Preserve the stream definition across broker restarts. Probe messages still expire.
            storage: StorageType::File,
            num_replicas: replicas,
            max_age: Duration::from_secs(60),
            max_messages: 10_000,
            max_bytes: 4 << 20,
            discard: DiscardPolicy::New,
            ..Config::default()
        })
        .await?
    } else {
        js.get_stream(PROBE).await?
    };
    let cfg = &stream.cached_info().config;
    ensure!(
        cfg.name == PROBE
            && cfg.subjects == subjects
            && cfg.num_replicas == replicas
            && cfg.max_age == Duration::from_secs(60)
            && cfg.republish.is_none()
            && cfg.subject_transform.is_none()
            && cfg.sources.is_none()
            && cfg.mirror.is_none()
            && !cfg.no_ack,
        "unsafe verification guard probe configuration"
    );
    ensure!(
        cfg.storage == StorageType::File,
        "{PROBE} requires file storage. Have the storage operator migrate only the guard probe and preserve the journal and evidence."
    );
    if replicas > 1 {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let info = stream.get_info().await?;
                if info.cluster.is_some_and(|c| {
                    c.leader.is_some() && c.replicas.iter().filter(|p| p.current && !p.offline).count() >= replicas / 2
                }) {
                    break Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("probe quorum did not form")??;
    }
    let prefix = format!("{PROBE_PREFIX}.{}", Uuid::new_v4().simple());
    let filter = format!("{prefix}.*.*");
    let first = format!("{prefix}.one.a");
    let other = format!("{prefix}.two.b");
    let head = publish(js, PROBE, first, &filter, 0, vec![1])
        .await
        .context("seed project guard probe")?;
    ensure!(
        matches!(
            publish(js, PROBE, other.clone(), &filter, 0, vec![2]).await,
            Err(AppendError::Conflict)
        ),
        "broker did not reject a stale cross-subject publish"
    );
    publish(js, PROBE, other, &filter, head, vec![3])
        .await
        .context("advance project guard probe")?;
    Ok(())
}

pub(super) async fn publish(
    js: &jetstream::Context,
    stream: &str,
    subject: String,
    filter: &str,
    head: u64,
    bytes: Vec<u8>,
) -> Result<u64, AppendError> {
    let message = PublishMessage::build()
        .payload(bytes.into())
        .expected_stream(stream)
        .expected_last_subject_sequence(head)
        .header(FILTER_HEADER, filter);
    let ack = js
        .send_publish(subject, message)
        .await
        .map_err(classify)?
        .await
        .map_err(classify)?;
    if ack.stream != stream || ack.duplicate || ack.sequence <= head {
        return Err(AppendError::Unknown("invalid journal acknowledgement".into()));
    }
    Ok(ack.sequence)
}

fn classify(error: PublishError) -> AppendError {
    let code = std::error::Error::source(&error)
        .and_then(|cause| cause.downcast_ref::<jetstream::Error>())
        .map(|cause| cause.error_code());
    match (error.kind(), code) {
        (PublishErrorKind::WrongLastSequence, _) | (_, Some(ErrorCode::STREAM_WRONG_LAST_SEQUENCE_CONSTANT)) => {
            AppendError::Conflict
        }
        (PublishErrorKind::StreamNotFound | PublishErrorKind::MaxPayloadExceeded, _)
        | (
            _,
            Some(
                ErrorCode::STREAM_LIMITS
                | ErrorCode::STREAM_MESSAGE_EXCEEDS_MAXIMUM
                | ErrorCode::STREAM_MAX_STREAM_BYTES_EXCEEDED
                | ErrorCode::STORAGE_RESOURCES_EXCEEDED,
            ),
        ) => AppendError::Unavailable(error.to_string()),
        _ => AppendError::Unknown(error.to_string()),
    }
}
