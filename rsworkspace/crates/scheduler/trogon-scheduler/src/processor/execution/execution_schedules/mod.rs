//! Concrete execution-schedule operations against JetStream.
//!
//! Upsert purges the deterministic subject and publishes a replacement.
//! JetStream remembers message ids after a purge, so each replacement needs
//! its own publish id. A wakeup's logical identity comes from the schedule
//! and intended instant. User dispatches retain the recorded event id.

use async_nats::HeaderMap;
use bytes::Bytes;
use std::future::IntoFuture;
use trogon_nats::jetstream::{JetStreamPublisher, JetStreamSubjectPurger, PurgeOutcome};

use crate::commands::domain::SamplingSubject;
use crate::constants::NATS_MSG_ID_HEADER;
use crate::processor::execution::reconciliation::{DispatchRequest, ScheduleRequest, ScheduleSubject};

/// Error raised while writing an execution-schedule operation. Every variant is
/// a transient NATS failure: the record must not be acknowledged and should be
/// retried.
#[derive(Debug, thiserror::Error)]
pub enum ExecutionScheduleWriteError {
    #[error("could not sample the latest execution stream payload: {source}")]
    Sample {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// Purging the execution subject failed.
    #[error("execution subject purge failed: {source}")]
    Purge {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// Publishing the execution schedule message failed.
    #[error("execution schedule publish failed: {source}")]
    Publish {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The publish was sent but its acknowledgement failed.
    #[error("execution schedule publish ack failed: {source}")]
    Ack {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

impl ExecutionScheduleWriteError {
    /// Every execution schedule write failure is transient and safe to retry.
    pub fn is_transient(&self) -> bool {
        true
    }
}

/// Read only the requested payload from the execution stream. A sampled
/// message cannot supply schedule identity, transport or tracing headers.
pub trait LatestPayload {
    fn latest_payload(
        &self,
        subject: &SamplingSubject,
    ) -> impl Future<Output = Result<Bytes, ExecutionScheduleWriteError>> + Send;
}

impl LatestPayload for async_nats::jetstream::stream::Stream {
    async fn latest_payload(&self, subject: &SamplingSubject) -> Result<Bytes, ExecutionScheduleWriteError> {
        self.direct_get_last_for_subject(subject.as_str())
            .await
            .map(|message| message.payload)
            .map_err(|source| ExecutionScheduleWriteError::Sample {
                source: Box::new(source),
            })
    }
}

/// Writes execution-schedule side effects against a concrete JetStream
/// publisher and purger.
#[derive(Debug, Clone)]
pub struct ExecutionScheduleWriter<P, U> {
    publisher: P,
    purger: U,
}

impl<P, U> ExecutionScheduleWriter<P, U>
where
    P: JetStreamPublisher,
    U: JetStreamSubjectPurger,
{
    /// Wraps a concrete publisher and purger.
    pub fn new(publisher: P, purger: U) -> Self {
        Self { publisher, purger }
    }

    /// Purge-then-publish upsert for an enabled execution schedule.
    ///
    /// `msg_id` identifies the event that requested the replacement and
    /// `trace_headers` carries the propagated trace context; scheduler-owned
    /// headers from the request always win over both.
    pub async fn upsert(
        &self,
        request: &ScheduleRequest,
        msg_id: &str,
        trace_headers: &HeaderMap,
    ) -> Result<(), ExecutionScheduleWriteError> {
        self.purge(request.subject()).await?;

        let headers = build_headers(request, msg_id, trace_headers);
        let payload = Bytes::copy_from_slice(request.payload());

        let ack = self
            .publisher
            .publish_with_headers(request.subject().as_str().to_string(), headers, payload)
            .await
            .map_err(|source| ExecutionScheduleWriteError::Publish {
                source: Box::new(source),
            })?;

        ack.into_future()
            .await
            .map_err(|source| ExecutionScheduleWriteError::Ack {
                source: Box::new(source),
            })?;

        Ok(())
    }

    pub async fn dispatch(
        &self,
        request: &DispatchRequest,
        msg_id: &str,
        trace_headers: &HeaderMap,
    ) -> Result<(), ExecutionScheduleWriteError>
    where
        U: LatestPayload,
    {
        let headers = build_dispatch_headers(request, msg_id, trace_headers);
        let payload = match request.sampling_subject() {
            Some(subject) => self.purger.latest_payload(subject).await?,
            None => Bytes::copy_from_slice(request.payload()),
        };

        let ack = self
            .publisher
            .publish_with_headers(request.subject().as_str().to_string(), headers, payload)
            .await
            .map_err(|source| ExecutionScheduleWriteError::Publish {
                source: Box::new(source),
            })?;

        ack.into_future()
            .await
            .map_err(|source| ExecutionScheduleWriteError::Ack {
                source: Box::new(source),
            })?;

        Ok(())
    }

    /// Purge-only operation for pause/remove. Purging an already-absent subject
    /// is a success.
    pub async fn purge(&self, subject: &ScheduleSubject) -> Result<(), ExecutionScheduleWriteError> {
        let response = self
            .purger
            .purge_subject_messages(subject.as_str())
            .await
            .map_err(|source| ExecutionScheduleWriteError::Purge {
                source: Box::new(source),
            })?;

        if !response.is_success() {
            return Err(ExecutionScheduleWriteError::Purge {
                source: Box::new(UnacknowledgedPurgeError),
            });
        }

        Ok(())
    }
}

/// The server answered the purge without a transport error but did not
/// acknowledge it as successful.
#[derive(Debug, thiserror::Error)]
#[error("purge was not acknowledged as successful by the server")]
struct UnacknowledgedPurgeError;

fn build_headers(request: &ScheduleRequest, msg_id: &str, trace_headers: &HeaderMap) -> HeaderMap {
    let mut headers = trace_headers.clone();
    for header in request.headers() {
        headers.insert(header.name().as_str(), header.value().as_str());
    }
    headers.insert(NATS_MSG_ID_HEADER, format!("{msg_id}:{}", uuid::Uuid::now_v7()));
    headers
}

fn build_dispatch_headers(request: &DispatchRequest, msg_id: &str, trace_headers: &HeaderMap) -> HeaderMap {
    let mut headers = trace_headers.clone();
    for header in request.headers() {
        headers.insert(header.name().as_str(), header.value().as_str());
    }
    headers.insert(NATS_MSG_ID_HEADER, msg_id);
    headers
}

#[cfg(test)]
mod tests;
