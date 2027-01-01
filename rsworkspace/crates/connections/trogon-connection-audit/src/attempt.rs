//! Acceptance for an onboarding identity probe, keyed by the authorization attempt.

use std::num::NonZeroUsize;
use std::time::SystemTime;

use async_nats::HeaderMap;
use async_nats::header::NATS_EXPECTED_STREAM;
use async_nats::jetstream::{self, context::PublishErrorKind, stream::Config};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use trogon_nats::jetstream::{PublishOutcome, publish_event};

use crate::{DEFAULT_AUDIT_ACK_TIMEOUT, connection_audit_stream_config};
use constants::MAX_IDENTIFIER_BYTES;
pub use constants::{IDENTITY_PROBE_AUDIT_STREAM_NAME, IDENTITY_PROBE_AUDIT_SUBJECT_PREFIX};

mod constants;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct IdentityProbeAccepted {
    pub tenant_id: String,
    pub project_id: String,
    pub attempt_id: String,
    /// The connection selected by the attempt, even if it never activates.
    pub connection_id: String,
    pub initiating_principal: String,
    pub worker_id: String,
    pub connector_id: String,
    pub release_id: String,
    pub release_definition_sha256: [u8; 32],
    pub correlation_id: String,
    pub accepted_at: SystemTime,
}

impl IdentityProbeAccepted {
    pub fn nats_subject(&self) -> Result<String, IdentityProbeAuditError> {
        Self::nats_subject_for(&self.tenant_id, &self.project_id, &self.attempt_id)
    }

    /// Locates the record even when verification never activated a connection.
    pub fn nats_subject_for(tenant: &str, project: &str, attempt: &str) -> Result<String, IdentityProbeAuditError> {
        if ![tenant, project, attempt].into_iter().all(valid_identifier) {
            return Err(IdentityProbeAuditError::InvalidFact);
        }
        // Encode each component separately to preserve boundaries and avoid
        // treating identifier characters as NATS subject syntax.
        Ok(format!(
            "{IDENTITY_PROBE_AUDIT_SUBJECT_PREFIX}.{}.{}.{}",
            hex::encode(tenant),
            hex::encode(project),
            hex::encode(attempt)
        ))
    }

    fn validate(&self) -> Result<(), IdentityProbeAuditError> {
        if ![
            self.connection_id.as_str(),
            self.initiating_principal.as_str(),
            self.worker_id.as_str(),
            self.connector_id.as_str(),
            self.release_id.as_str(),
            self.correlation_id.as_str(),
        ]
        .into_iter()
        .all(valid_identifier)
        {
            return Err(IdentityProbeAuditError::InvalidFact);
        }
        Ok(())
    }
}

fn valid_identifier(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= MAX_IDENTIFIER_BYTES && !value.chars().any(char::is_control)
}

pub fn identity_probe_audit_stream_config(replicas: NonZeroUsize) -> Config {
    Config {
        name: IDENTITY_PROBE_AUDIT_STREAM_NAME.to_owned(),
        subjects: vec![format!("{IDENTITY_PROBE_AUDIT_SUBJECT_PREFIX}.>")],
        ..connection_audit_stream_config(replicas)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IdentityProbeAuditError {
    #[error("invalid identity probe audit fact")]
    InvalidFact,
    #[error("identity probe audit stream is unavailable or has an unsafe configuration")]
    Unavailable,
    #[error("identity probe was already accepted for this attempt")]
    AlreadyAccepted,
    #[error("identity probe audit append could not be confirmed")]
    Unacknowledged,
}

#[derive(Clone)]
pub struct IdentityProbeAuditWriter {
    js: jetstream::Context,
}

impl IdentityProbeAuditWriter {
    pub async fn open(js: jetstream::Context) -> Result<Self, IdentityProbeAuditError> {
        let stream = js
            .get_stream(IDENTITY_PROBE_AUDIT_STREAM_NAME)
            .await
            .map_err(|_| IdentityProbeAuditError::Unavailable)?;
        let config = &stream.cached_info().config;
        trogon_decider_nats::require_protected_history(config).map_err(|_| IdentityProbeAuditError::Unavailable)?;
        if config.subjects != [format!("{IDENTITY_PROBE_AUDIT_SUBJECT_PREFIX}.>")]
            || !config.sources.as_ref().is_none_or(Vec::is_empty)
            || config.mirror.is_some()
        {
            return Err(IdentityProbeAuditError::Unavailable);
        }
        Ok(Self { js })
    }

    /// Only a fresh, acknowledged append authorizes the provider call.
    /// A lost acknowledgement leaves the outcome uncertain and cannot permit
    /// another caller to act on the stored record.
    pub async fn append(&self, fact: &IdentityProbeAccepted) -> Result<(), IdentityProbeAuditError> {
        fact.validate()?;
        let subject = fact.nats_subject()?;
        let payload = serde_json::to_vec(fact).map_err(|_| IdentityProbeAuditError::InvalidFact)?;
        let mut headers = HeaderMap::new();
        headers.insert(NATS_EXPECTED_STREAM, IDENTITY_PROBE_AUDIT_STREAM_NAME);
        headers.insert(async_nats::header::NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, "0");
        match publish_event(
            &self.js,
            subject,
            headers,
            Bytes::from(payload),
            DEFAULT_AUDIT_ACK_TIMEOUT,
        )
        .await
        {
            PublishOutcome::Published(ack)
                if ack.stream == IDENTITY_PROBE_AUDIT_STREAM_NAME && ack.sequence > 0 && !ack.duplicate =>
            {
                Ok(())
            }
            PublishOutcome::AckFailed(error) if error.kind() == PublishErrorKind::WrongLastSequence => {
                Err(IdentityProbeAuditError::AlreadyAccepted)
            }
            _ => Err(IdentityProbeAuditError::Unacknowledged),
        }
    }
}
