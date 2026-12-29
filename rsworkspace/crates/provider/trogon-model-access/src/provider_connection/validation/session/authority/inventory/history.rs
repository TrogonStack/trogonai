//! Protected attempt-approval history. Each subject accepts one grant then one
//! irreversible withdrawal. Deployment provisions the stream and broker write
//! grants by role; this type never creates or replaces history.

mod constants;

use async_nats::{
    HeaderMap,
    header::{NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_EXPECTED_STREAM},
    jetstream::{
        Context,
        context::{PublishError, PublishErrorKind},
        message::StreamMessage,
        stream::{Info, LastRawMessageErrorKind, Stream},
    },
};
use axum::body::Bytes;
use trogon_nats::jetstream::{PublishOutcome, publish_event};

use self::constants::{GRANT_BYTES, RECORD_VERSION, REVOKED};
use super::super::super::constants::ACK_TIMEOUT;
use super::super::super::invocations::check_history;
use super::{APPROVAL_STREAM, GrantError, TenantAccount, approval_subjects};
use futures_util::StreamExt as _;

/// Write-once approval rows for one tenant on the deployment approval stream.
#[derive(Clone)]
pub(super) struct History {
    tenant: TenantAccount,
    context: Context,
    stream: Stream,
}

fn check(info: &Info, tenant: &TenantAccount) -> Result<(), GrantError> {
    check_history(info, APPROVAL_STREAM, |subjects| {
        // STREAM.MSG.GET grants access to every message in this stream.
        subjects == [approval_subjects(tenant)]
    })
}

fn encode_grant(digest: &[u8; 32], expires_at_ms: u64) -> Bytes {
    let mut payload = Vec::with_capacity(GRANT_BYTES);
    payload.push(RECORD_VERSION);
    payload.extend_from_slice(digest);
    payload.extend_from_slice(&expires_at_ms.to_be_bytes());
    payload.into()
}

fn decode_grant(payload: &[u8]) -> Option<([u8; 32], u64)> {
    if payload.len() != GRANT_BYTES || payload[0] != RECORD_VERSION {
        return None;
    }
    let mut digest = [0_u8; 32];
    digest.copy_from_slice(&payload[1..33]);
    let expires_at_ms = u64::from_be_bytes(payload[33..41].try_into().ok()?);
    Some((digest, expires_at_ms))
}

fn is_revoked(payload: &[u8]) -> bool {
    payload == REVOKED
}

impl History {
    /// Bind without provisioning. Every owner replica must share this history.
    pub(super) async fn open(js: &Context, tenant: &TenantAccount) -> Result<Self, GrantError> {
        let stream = js
            .get_stream(APPROVAL_STREAM)
            .await
            .map_err(|_| GrantError::Unavailable)?;
        check(stream.cached_info(), tenant)?;
        Ok(Self {
            tenant: tenant.clone(),
            context: js.clone(),
            stream,
        })
    }

    async fn verify(&self) -> Result<(), GrantError> {
        let info = self.stream.get_info().await.map_err(|_| GrantError::Unavailable)?;
        if info.created != self.stream.cached_info().created {
            return Err(GrantError::Unavailable);
        }
        check(&info, &self.tenant)
    }

    fn require_subject(&self, subject: &str) -> Result<(), GrantError> {
        let prefix = format!("{}.model-access.approvals.", self.tenant);
        let Some(rest) = subject.strip_prefix(&prefix) else {
            return Err(GrantError::Denied);
        };
        let mut parts = rest.split('.');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(role), Some(attempt), None)
                if matches!(
                    role,
                    "launch" | "primary" | "source" | "turn" | "scheduler" | "exit-observer"
                ) && attempt.len() == 64
                    && attempt.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                Ok(())
            }
            _ => Err(GrantError::Denied),
        }
    }

    /// Create the only legal grant for this subject. Later writes, including a
    /// grant after withdrawal, are permanent replays.
    pub(super) async fn grant(&self, subject: &str, digest: &[u8; 32], expires_at_ms: u64) -> Result<u64, GrantError> {
        self.require_subject(subject)?;
        if expires_at_ms == 0 {
            return Err(GrantError::Denied);
        }
        self.verify().await?;
        let mut headers = HeaderMap::new();
        headers.insert(NATS_EXPECTED_STREAM, APPROVAL_STREAM);
        headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, "0");
        let outcome = publish_event(
            &self.context,
            subject.to_owned(),
            headers,
            encode_grant(digest, expires_at_ms),
            ACK_TIMEOUT,
        )
        .await;
        let revision = require_create(outcome)?;
        self.verify().await.map_err(|_| GrantError::Unavailable)?;
        Ok(revision)
    }

    /// Withdraw the live grant at an exact positive subject sequence. A second
    /// withdrawal or a raw reissue after this marker is denied.
    pub(super) async fn revoke(&self, subject: &str, revision: u64) -> Result<(), GrantError> {
        self.require_subject(subject)?;
        if revision == 0 {
            return Err(GrantError::Denied);
        }
        self.verify().await?;
        let mut headers = HeaderMap::new();
        headers.insert(NATS_EXPECTED_STREAM, APPROVAL_STREAM);
        headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, revision.to_string());
        let outcome = publish_event(
            &self.context,
            subject.to_owned(),
            headers,
            Bytes::from_static(REVOKED),
            ACK_TIMEOUT,
        )
        .await;
        match outcome {
            PublishOutcome::Published(ack) if ack.stream == APPROVAL_STREAM && ack.sequence > 0 && !ack.duplicate => {}
            PublishOutcome::AckFailed(error) if error.kind() == PublishErrorKind::WrongLastSequence => {
                return match decode_row(&self.latest(subject).await?, subject)? {
                    Row::Revoked => Err(GrantError::Revoked),
                    Row::Granted { .. } => Err(GrantError::Denied),
                };
            }
            _ => return Err(GrantError::Unavailable),
        }
        self.verify().await.map_err(|_| GrantError::Unavailable)?;
        Ok(())
    }

    /// Return the live grant revision and expiry when the digest matches.
    pub(super) async fn current(&self, subject: &str, digest: &[u8; 32]) -> Result<(u64, u64), GrantError> {
        self.require_subject(subject)?;
        self.verify().await?;
        let message = self.latest(subject).await?;
        // A raw publish after withdrawal must never make a grant current again.
        // The stream forbids deletion and purge, so only a singleton is live.
        let mut rows = self
            .stream
            .info_with_subjects(subject.to_owned())
            .await
            .map_err(|_| GrantError::Unavailable)?;
        match rows.next().await {
            Some(Ok((key, 1))) if key == subject => {}
            Some(Ok(_)) => return Err(GrantError::Revoked),
            _ => return Err(GrantError::Unavailable),
        }
        self.verify().await?;
        match decode_row(&message, subject)? {
            Row::Granted {
                revision,
                digest: stored,
                expires_at_ms,
            } if &stored == digest => Ok((revision, expires_at_ms)),
            Row::Granted { .. } => Err(GrantError::Denied),
            Row::Revoked => Err(GrantError::Revoked),
        }
    }

    /// True only when this subject has never received a row. Any grant or
    /// tombstone means the key is not absent.
    #[cfg(any(test, feature = "team-sessions"))]
    pub(super) async fn is_absent(&self, subject: &str) -> Result<bool, GrantError> {
        self.require_subject(subject)?;
        self.verify().await?;
        match self.stream.get_last_raw_message_by_subject(subject).await {
            Ok(_) => Ok(false),
            Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Ok(true),
            Err(_) => Err(GrantError::Unavailable),
        }
    }

    async fn latest(&self, subject: &str) -> Result<StreamMessage, GrantError> {
        match self.stream.get_last_raw_message_by_subject(subject).await {
            Ok(message) => Ok(message),
            Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Err(GrantError::Denied),
            Err(_) => Err(GrantError::Unavailable),
        }
    }
}

enum Row {
    Granted {
        revision: u64,
        digest: [u8; 32],
        expires_at_ms: u64,
    },
    Revoked,
}

fn decode_row(message: &StreamMessage, subject: &str) -> Result<Row, GrantError> {
    if message.subject.as_str() != subject || message.sequence == 0 {
        return Err(GrantError::Unavailable);
    }
    if is_revoked(&message.payload) {
        return Ok(Row::Revoked);
    }
    let Some((digest, expires_at_ms)) = decode_grant(&message.payload) else {
        return Err(GrantError::Denied);
    };
    if expires_at_ms == 0 {
        return Err(GrantError::Denied);
    }
    Ok(Row::Granted {
        revision: message.sequence,
        digest,
        expires_at_ms,
    })
}

fn require_create(outcome: PublishOutcome<PublishError>) -> Result<u64, GrantError> {
    match outcome {
        PublishOutcome::Published(ack) if ack.stream == APPROVAL_STREAM && ack.sequence > 0 && !ack.duplicate => {
            Ok(ack.sequence)
        }
        PublishOutcome::AckFailed(error) if error.kind() == PublishErrorKind::WrongLastSequence => {
            Err(GrantError::Replay)
        }
        _ => Err(GrantError::ClaimUnconfirmed),
    }
}
