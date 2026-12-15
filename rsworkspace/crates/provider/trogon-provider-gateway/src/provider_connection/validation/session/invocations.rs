//! The model service must win a durable claim before starting provider work.
//! A grant, attempt or process replacement must never reset an invocation ID.

use std::time::Duration;

use async_nats::{
    HeaderMap,
    header::{NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_EXPECTED_STREAM},
    jetstream::{
        Context,
        context::{PublishError, PublishErrorKind},
        stream::{Info, Stream},
    },
};
use trogon_decider_nats::require_protected_history;
use trogon_nats::jetstream::{PublishOutcome, publish_event};
use uuid::Uuid;

use super::{GrantError, TenantAccount};

pub const PRIMARY_INVOCATIONS_STREAM: &str = "PROVIDER_PRIMARY_INVOCATIONS";
pub const PRIMARY_INVOCATIONS_SUBJECTS: &str = "model-access.invocations.primary.*.*";
const ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Write authority for the deployment's existing primary invocation stream.
pub struct PrimaryInvocationLedger {
    context: Context,
    stream: Stream,
}

fn check(info: &Info) -> Result<(), GrantError> {
    check_history(info, PRIMARY_INVOCATIONS_STREAM, |subjects| {
        subjects == [PRIMARY_INVOCATIONS_SUBJECTS]
    })
}

pub(super) fn check_history(
    info: &Info,
    name: &str,
    matches: impl FnOnce(&[String]) -> bool,
) -> Result<(), GrantError> {
    let config = &info.config;
    if config.name != name
        || !matches(&config.subjects)
        || config.mirror.is_some()
        || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        || config.republish.is_some()
        || require_protected_history(config).is_err()
        || info.state.messages != info.state.last_sequence
    {
        return Err(GrantError::Unavailable);
    }
    Ok(())
}

impl PrimaryInvocationLedger {
    /// Bind without provisioning. Every model service replica must share this history.
    pub async fn open(context: &Context) -> Result<Self, GrantError> {
        let stream = context
            .get_stream(PRIMARY_INVOCATIONS_STREAM)
            .await
            .map_err(|_| GrantError::Unavailable)?;
        check(stream.cached_info())?;
        Ok(Self {
            context: context.clone(),
            stream,
        })
    }

    async fn current(&self) -> Result<(), GrantError> {
        let info = self.stream.get_info().await.map_err(|_| GrantError::Unavailable)?;
        if info.created != self.stream.cached_info().created {
            return Err(GrantError::Unavailable);
        }
        check(&info)
    }

    pub(super) async fn claim(&self, tenant: &TenantAccount, id: Uuid) -> Result<(), GrantError> {
        self.current().await?;
        let subject = format!("model-access.invocations.primary.{tenant}.{id}");
        let mut headers = HeaderMap::new();
        headers.insert(NATS_EXPECTED_STREAM, PRIMARY_INVOCATIONS_STREAM);
        headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, "0");
        let marker = axum::body::Bytes::from_static(b"claimed");
        require_first_write(publish_event(&self.context, subject, headers, marker, ACK_TIMEOUT).await)?;
        self.current().await.map_err(|_| GrantError::ClaimUnconfirmed)
    }
}

fn require_first_write(outcome: PublishOutcome<PublishError>) -> Result<(), GrantError> {
    match outcome {
        PublishOutcome::Published(ack)
            if ack.stream == PRIMARY_INVOCATIONS_STREAM && ack.sequence > 0 && !ack.duplicate =>
        {
            Ok(())
        }
        PublishOutcome::AckFailed(error) if error.kind() == PublishErrorKind::WrongLastSequence => {
            Err(GrantError::Replay)
        }
        // A read after a lost acknowledgement cannot establish which caller won.
        _ => Err(GrantError::ClaimUnconfirmed),
    }
}

#[cfg(test)]
mod tests;
