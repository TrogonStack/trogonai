use async_nats::header::NATS_MESSAGE_ID;
use async_nats::jetstream;
use async_nats::jetstream::stream::{RawMessageErrorKind, Stream};
use buffa::Message;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::{ConnectionAuditFact, connection_audit_fact};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionRef, InvocationId,
};

use crate::key::{AuditAuthorization, AuditFactKey, AuditFactKeyError, key_from_fact};
use crate::receipt::AuditAck;
use crate::stream::{ConnectionAuditStreamError, open_connection_audit_stream};

/// How the correlation id was bound.
///
/// The reviewed `ConnectionAuditFact` has no correlation field. The reader
/// therefore reports the correlation as caller-supplied unless an
/// authoritative owner record outside this crate proves it. It never treats
/// that value as a substitute for the accepted fact.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CorrelationAssurance {
    CallerSupplied,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuditReadQuery {
    tenant: NodeId,
    invocation: InvocationId,
    authorization: AuditAuthorization,
    correlation: AuditCorrelationId,
    connection: Option<ConnectionRef>,
}

impl AuditReadQuery {
    pub fn new(
        tenant: NodeId,
        invocation: InvocationId,
        authorization: AuditAuthorization,
        correlation: AuditCorrelationId,
        connection: Option<ConnectionRef>,
    ) -> Result<Self, AuditReadError> {
        let query = Self {
            tenant,
            invocation,
            authorization,
            correlation,
            connection,
        };
        query.validate()?;
        Ok(query)
    }

    pub fn validate(&self) -> Result<(), AuditReadError> {
        if self.tenant.value.is_empty() {
            return Err(AuditReadError::Key(AuditFactKeyError::MissingTenant));
        }
        if self.invocation.value.is_empty() {
            return Err(AuditReadError::Key(AuditFactKeyError::MissingInvocation));
        }
        let correlation = self.correlation.value.as_str();
        if correlation.is_empty()
            || correlation.len() > 128
            || !correlation
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._:/@+~[]-".contains(&byte))
        {
            return Err(AuditReadError::Key(AuditFactKeyError::InvalidCorrelation));
        }
        if let Some(connection) = &self.connection {
            key_for_filter(self, connection.clone())?;
        }
        Ok(())
    }

    pub const fn tenant(&self) -> &NodeId {
        &self.tenant
    }

    pub const fn invocation(&self) -> &InvocationId {
        &self.invocation
    }

    pub const fn authorization(&self) -> &AuditAuthorization {
        &self.authorization
    }

    pub const fn correlation(&self) -> &AuditCorrelationId {
        &self.correlation
    }

    pub const fn connection(&self) -> Option<&ConnectionRef> {
        self.connection.as_ref()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuditedFact {
    pub acknowledgement: AuditAck,
    pub fact: ConnectionAuditFact,
    pub correlation_assurance: CorrelationAssurance,
}

#[derive(Debug, thiserror::Error)]
pub enum AuditReadError {
    #[error(transparent)]
    Key(#[from] AuditFactKeyError),
    #[error(transparent)]
    Stream(#[from] ConnectionAuditStreamError),
    #[error("no accepted connection audit fact exists for the exact binding")]
    NotFound,
    #[error("the invocation is not accepted: {0}")]
    NotAccepted(&'static str),
    #[error("the invocation has conflicting accepted facts")]
    Ambiguous,
    #[error("the audit fact sequence is invalid")]
    InvalidSequence,
    #[error("the stored audit fact is not on its exact subject")]
    SubjectMismatch,
    #[error("the stored audit fact could not be decoded")]
    Decode,
    #[error("the connection audit stream is unavailable")]
    Unavailable,
}

/// Reads accepted facts from the protected audit stream.
#[derive(Clone)]
pub struct ConnectionAuditReader {
    stream: Stream,
    stream_name: String,
}

impl ConnectionAuditReader {
    pub fn new(stream: Stream) -> Self {
        let stream_name = stream.cached_info().config.name.clone();
        Self { stream, stream_name }
    }

    pub async fn open(js: &jetstream::Context, stream_name: &str) -> Result<Self, AuditReadError> {
        let stream = open_connection_audit_stream(js, stream_name).await?;
        Ok(Self::new(stream))
    }

    pub fn stream_name(&self) -> &str {
        &self.stream_name
    }

    /// Reads a specific historical acceptance, including after completion.
    /// It is only evidence for publishing the terminal fact, never live admission.
    pub async fn accepted_receipt(
        &self,
        query: &AuditReadQuery,
        sequence: u64,
        event_id: &str,
    ) -> Result<AuditedFact, AuditReadError> {
        query.validate()?;
        let message = self.stream.get_raw_message(sequence).await.map_err(|error| {
            if error.kind() == RawMessageErrorKind::NoMessageFound {
                AuditReadError::NotFound
            } else {
                AuditReadError::Unavailable
            }
        })?;
        if message.sequence != sequence
            || event_id.is_empty()
            || message.headers.get(NATS_MESSAGE_ID).map(|value| value.as_str()) != Some(event_id)
        {
            return Err(AuditReadError::InvalidSequence);
        }
        let fact = self
            .observe(query, message.subject.as_str(), &message)?
            .ok_or(AuditReadError::NotFound)?;
        if !matches!(fact.fact.as_ref(), Some(connection_audit_fact::Fact::Accepted(_))) {
            return Err(AuditReadError::NotAccepted("receipt is not an acceptance fact"));
        }
        let key = key_from_fact(&fact, query.correlation.clone())?;
        Ok(AuditedFact {
            acknowledgement: AuditAck::from_parts(event_id.to_owned(), self.stream_name.clone(), sequence, false, key),
            fact,
            correlation_assurance: CorrelationAssurance::CallerSupplied,
        })
    }

    /// Returns the accepted fact for the exact tenant, invocation and
    /// authorization binding, or a fail-closed error. A relay journal row is
    /// not consulted and cannot substitute for the fact.
    pub async fn accepted(&self, query: &AuditReadQuery) -> Result<AuditedFact, AuditReadError> {
        query.validate()?;
        let filter = match &query.connection {
            Some(connection) => {
                let key = key_for_filter(query, connection.clone())?;
                key.subject()?
            }
            None => AuditFactKey::tenant_invocation_filter(&query.tenant, &query.invocation)?,
        };
        let mut observed = Vec::new();
        let mut next_sequence = 1;
        loop {
            match self
                .stream
                .get_first_raw_message_by_subject(&filter, next_sequence)
                .await
            {
                Ok(message) => {
                    next_sequence = message.sequence.saturating_add(1);
                    if let Some(fact) = self.observe(query, &message.subject, &message)? {
                        observed.push((message.sequence, message.subject.clone(), message, fact));
                    }
                }
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(_) => return Err(AuditReadError::Unavailable),
            }
        }
        if observed.is_empty() {
            return Err(AuditReadError::NotFound);
        }
        let subject = observed[0].1.clone();
        if observed.iter().any(|entry| entry.1 != subject) {
            return Err(AuditReadError::Ambiguous);
        }
        let mut seen_any = false;
        let mut accepted = None;
        let mut terminal = None;
        for (sequence, _, message, fact) in &observed {
            match fact.fact.as_ref() {
                Some(connection_audit_fact::Fact::Accepted(_)) => {
                    if seen_any {
                        return Err(AuditReadError::InvalidSequence);
                    }
                    seen_any = true;
                    accepted = Some((*sequence, message, fact));
                }
                Some(connection_audit_fact::Fact::Denied(_)) => {
                    if seen_any {
                        return Err(AuditReadError::InvalidSequence);
                    }
                    seen_any = true;
                    terminal = Some(());
                }
                Some(connection_audit_fact::Fact::Completed(_)) => {
                    if !seen_any || accepted.is_none() || terminal.is_some() {
                        return Err(AuditReadError::InvalidSequence);
                    }
                    terminal = Some(());
                }
                None => return Err(AuditReadError::InvalidSequence),
            }
        }
        let Some((sequence, message, fact)) = accepted else {
            return Err(AuditReadError::NotAccepted("no acceptance fact"));
        };
        if terminal.is_some() {
            return Err(AuditReadError::NotAccepted("invocation is terminal"));
        }
        let event_id = message
            .headers
            .get(NATS_MESSAGE_ID)
            .map(|value| value.as_str().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or(AuditReadError::SubjectMismatch)?;
        let key = key_from_fact(fact, query.correlation.clone())?;
        if key.authorization() != query.authorization() {
            return Err(AuditReadError::NotFound);
        }
        Ok(AuditedFact {
            acknowledgement: AuditAck::from_parts(event_id, self.stream_name.clone(), sequence, false, key),
            fact: fact.clone(),
            correlation_assurance: CorrelationAssurance::CallerSupplied,
        })
    }

    fn observe(
        &self,
        query: &AuditReadQuery,
        subject: &str,
        message: &async_nats::jetstream::message::StreamMessage,
    ) -> Result<Option<ConnectionAuditFact>, AuditReadError> {
        let fact = ConnectionAuditFact::decode_from_slice(&message.payload).map_err(|_| AuditReadError::Decode)?;
        if fact.tenant.as_option() != Some(&query.tenant) || fact.invocation_id.as_option() != Some(&query.invocation) {
            return Ok(None);
        }
        let key = match key_from_fact(&fact, query.correlation.clone()) {
            Ok(key) => key,
            Err(AuditFactKeyError::MissingAuthorization) => return Ok(None),
            Err(error) => return Err(AuditReadError::Key(error)),
        };
        if key.authorization() != query.authorization() {
            return Ok(None);
        }
        if let Some(connection) = &query.connection
            && key.connection() != connection
        {
            return Ok(None);
        }
        if key.subject()? != subject {
            return Err(AuditReadError::SubjectMismatch);
        }
        Ok(Some(fact))
    }
}

fn key_for_filter(query: &AuditReadQuery, connection: ConnectionRef) -> Result<AuditFactKey, AuditReadError> {
    match &query.authorization {
        AuditAuthorization::Granted(grant) => Ok(AuditFactKey::granted(
            query.tenant.clone(),
            connection,
            query.invocation.clone(),
            grant.clone(),
            query.correlation.clone(),
        )?),
        AuditAuthorization::Workload(workload) => Ok(AuditFactKey::workload(
            query.tenant.clone(),
            connection,
            query.invocation.clone(),
            workload.clone(),
            query.correlation.clone(),
        )?),
        AuditAuthorization::ModelInference(workload) => Ok(AuditFactKey::model_inference(
            query.tenant.clone(),
            connection,
            query.invocation.clone(),
            workload.clone(),
            query.correlation.clone(),
        )?),
        AuditAuthorization::IdentityProbe(attempt) => Ok(AuditFactKey::identity_probe(
            query.tenant.clone(),
            connection,
            query.invocation.clone(),
            attempt.clone(),
            query.correlation.clone(),
        )?),
    }
}
