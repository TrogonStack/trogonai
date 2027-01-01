use std::time::Duration;

use async_nats::HeaderMap;
use async_nats::header::{HeaderValue, NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_MESSAGE_ID};
use async_nats::jetstream::stream::{RawMessageErrorKind, Stream};
use async_nats::jetstream::{self};
use buffa::Message;
use bytes::Bytes;
use trogon_nats::jetstream::{PublishOutcome, publish_event};
use trogonai_connection_audit_proto::audit::v1alpha1::{ConnectionAuditFact, connection_audit_fact};

use crate::key::{AuditAuthorization, AuditFactKey, AuditFactKeyError};
use crate::reader::ConnectionAuditReader;
use crate::receipt::AuditAck;
use crate::stream::{ConnectionAuditStreamError, open_connection_audit_stream};

mod constants;

pub use constants::DEFAULT_AUDIT_ACK_TIMEOUT;

#[derive(Debug, thiserror::Error)]
pub enum AuditWriteError {
    #[error(transparent)]
    Key(#[from] AuditFactKeyError),
    #[error("connection audit stream is unavailable")]
    Unavailable,
    #[error("connection audit stream did not acknowledge the exact fact")]
    Unacknowledged,
    #[error("the deterministic event id already stores a different fact")]
    Conflict,
    #[error("the audit event id is invalid")]
    InvalidEventId,
    #[error("the stored audit fact could not be decoded")]
    Decode,
    #[error(transparent)]
    Stream(#[from] ConnectionAuditStreamError),
}

/// Appends typed `ConnectionAuditFact` messages to the protected audit stream.
#[derive(Clone)]
pub struct ConnectionAuditWriter {
    js: jetstream::Context,
    stream: Stream,
    stream_name: String,
    ack_timeout: Duration,
}

impl ConnectionAuditWriter {
    pub fn new(js: jetstream::Context, stream: Stream) -> Self {
        let stream_name = stream.cached_info().config.name.clone();
        Self {
            js,
            stream,
            stream_name,
            ack_timeout: DEFAULT_AUDIT_ACK_TIMEOUT,
        }
    }

    pub async fn open(js: jetstream::Context, stream_name: &str) -> Result<Self, AuditWriteError> {
        let stream = open_connection_audit_stream(&js, stream_name).await?;
        Ok(Self::new(js, stream))
    }

    #[must_use]
    pub const fn with_ack_timeout(mut self, ack_timeout: Duration) -> Self {
        self.ack_timeout = ack_timeout;
        self
    }

    pub fn stream_name(&self) -> &str {
        &self.stream_name
    }

    pub fn reader(&self) -> ConnectionAuditReader {
        ConnectionAuditReader::new(self.stream.clone())
    }

    /// Appends an accepted fact and returns only after JetStream acknowledges
    /// it. A timeout is reconciled by reading the exact subject back; an
    /// unconfirmed write never becomes an acknowledgement.
    pub async fn append_accepted(
        &self,
        key: &AuditFactKey,
        event_id: &str,
        fact: &ConnectionAuditFact,
    ) -> Result<AuditAck, AuditWriteError> {
        if !matches!(fact.fact.as_ref(), Some(connection_audit_fact::Fact::Accepted(_))) {
            return Err(AuditWriteError::Key(AuditFactKeyError::FactAuthorizationMismatch));
        }
        self.append(key, event_id, fact, None).await
    }

    /// Appends a terminal fact. The reader enforces that it follows the
    /// acceptance and that a terminal invocation is no longer admissible.
    pub async fn append_terminal(
        &self,
        key: &AuditFactKey,
        event_id: &str,
        fact: &ConnectionAuditFact,
    ) -> Result<AuditAck, AuditWriteError> {
        if matches!(fact.fact.as_ref(), Some(connection_audit_fact::Fact::Accepted(_))) {
            return Err(AuditWriteError::Key(AuditFactKeyError::FactAuthorizationMismatch));
        }
        self.append(key, event_id, fact, None).await
    }

    /// Completes an acknowledged acceptance once, even after the duplicate window expires.
    pub async fn append_completion_after(
        &self,
        acceptance: &AuditAck,
        event_id: &str,
        fact: &ConnectionAuditFact,
    ) -> Result<AuditAck, AuditWriteError> {
        if !matches!(fact.fact.as_ref(), Some(connection_audit_fact::Fact::Completed(_))) {
            return Err(AuditWriteError::Key(AuditFactKeyError::FactAuthorizationMismatch));
        }
        if acceptance.stream() != self.stream_name || acceptance.sequence() == 0 {
            return Err(AuditWriteError::Unacknowledged);
        }
        self.append(acceptance.key(), event_id, fact, Some(acceptance.sequence()))
            .await
    }

    async fn append(
        &self,
        key: &AuditFactKey,
        event_id: &str,
        fact: &ConnectionAuditFact,
        expected_sequence: Option<u64>,
    ) -> Result<AuditAck, AuditWriteError> {
        key.validate_fact(fact)?;
        validate_common_fact(fact)?;
        if event_id.is_empty() || event_id.len() > 256 {
            return Err(AuditWriteError::InvalidEventId);
        }
        let event_id_header = event_id
            .parse::<HeaderValue>()
            .map_err(|_| AuditWriteError::InvalidEventId)?;
        let subject = key.subject()?;
        let payload = fact.encode_to_vec();
        let mut headers = HeaderMap::new();
        headers.insert(NATS_MESSAGE_ID, event_id_header);
        if let Some(sequence) = expected_sequence {
            headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, HeaderValue::from(sequence));
        }
        let outcome = publish_event(
            &self.js,
            subject.clone(),
            headers,
            Bytes::from(payload.clone()),
            self.ack_timeout,
        )
        .await;
        match outcome {
            PublishOutcome::Published(ack) => {
                if ack.stream != self.stream_name {
                    return Err(AuditWriteError::Unavailable);
                }
                if ack.sequence == 0 {
                    return Err(AuditWriteError::Unacknowledged);
                }
                if ack.duplicate {
                    return self.reconcile(key, event_id, fact).await;
                }
                Ok(AuditAck::from_parts(
                    event_id.to_owned(),
                    ack.stream,
                    ack.sequence,
                    ack.duplicate,
                    key.clone(),
                ))
            }
            PublishOutcome::StoreFailed(_) if expected_sequence.is_some() => self.reconcile(key, event_id, fact).await,
            PublishOutcome::PublishFailed(_) | PublishOutcome::StoreFailed(_) => Err(AuditWriteError::Unavailable),
            PublishOutcome::AckFailed(_) | PublishOutcome::AckTimedOut(_) => self.reconcile(key, event_id, fact).await,
        }
    }

    /// Reads the exact subject back and returns the acknowledgement only when
    /// the deterministic id holds the exact same payload. A different payload
    /// under that id is a conflict, never a successful retry.
    pub async fn reconcile(
        &self,
        key: &AuditFactKey,
        event_id: &str,
        expected: &ConnectionAuditFact,
    ) -> Result<AuditAck, AuditWriteError> {
        key.validate_fact(expected)?;
        validate_common_fact(expected)?;
        let subject = key.subject()?;
        let expected_payload = expected.encode_to_vec();
        let mut next_sequence = 1;
        loop {
            match self
                .stream
                .get_first_raw_message_by_subject(&subject, next_sequence)
                .await
            {
                Ok(message) => {
                    next_sequence = message.sequence.saturating_add(1);
                    let stored_id = message
                        .headers
                        .get(NATS_MESSAGE_ID)
                        .map(|value| value.as_str())
                        .unwrap_or_default();
                    if stored_id != event_id {
                        continue;
                    }
                    if message.payload.as_ref() != expected_payload.as_slice() {
                        return Err(AuditWriteError::Conflict);
                    }
                    let stored_fact = ConnectionAuditFact::decode_from_slice(&message.payload)
                        .map_err(|_| AuditWriteError::Decode)?;
                    key.validate_fact(&stored_fact)?;
                    return Ok(AuditAck::from_parts(
                        event_id.to_owned(),
                        self.stream_name.clone(),
                        message.sequence,
                        true,
                        key.clone(),
                    ));
                }
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => {
                    return Err(AuditWriteError::Unacknowledged);
                }
                Err(_) => return Err(AuditWriteError::Unavailable),
            }
        }
    }
}

fn validate_common_fact(fact: &ConnectionAuditFact) -> Result<(), AuditWriteError> {
    if fact.tenant.as_option().is_none_or(|tenant| tenant.value.is_empty())
        || fact
            .principal
            .as_option()
            .is_none_or(|principal| principal.value.is_empty())
        || fact.invocation_id.as_option().is_none()
        || fact.occurred_at.as_option().is_none()
        || fact.connection_ref.as_option().is_none()
        || fact.authorization.is_none()
        || fact.fact.is_none()
    {
        return Err(AuditWriteError::Key(AuditFactKeyError::FactIdentityMismatch));
    }
    Ok(())
}

#[allow(dead_code)]
fn _authorization_is_grant(authorization: &AuditAuthorization) -> bool {
    matches!(authorization, AuditAuthorization::Granted(_))
}
