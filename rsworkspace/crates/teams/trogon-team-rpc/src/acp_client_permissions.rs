//! NATS grants for a Peer ACP client bound to one Session.
//!
//! Distinct from `acp_nats_agent::AgentPermissions`: that type covers the
//! agent-side responder. These grants cover prompt/cancel publish, client-ops
//! and responses JetStream access, and optional replies into a narrow
//! responder inbox.

use acp_nats::nats::{AcpStream, commands, subscriptions};
use acp_nats::{AcpPrefix, AcpSessionId};
use trogon_nats::DottedNatsToken;

/// NATS subject length limit used when building client connection grants.
const MAX_SUBJECT_BYTES: usize = 256;

/// Publish and subscribe allow-lists for one assigned ACP client connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpClientPermissions {
    publish_allow: Vec<String>,
    subscribe_allow: Vec<String>,
}

/// Invalid routing scope for an assigned ACP client.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AcpClientPermissionsError {
    #[error("expected a dedicated lowercase ACP prefix with letters, digits, underscores or hyphens")]
    InvalidPrefix,
    #[error("expected _INBOX followed by a private NATS partition")]
    InvalidInbox,
    #[error("client subject exceeds {MAX_SUBJECT_BYTES} bytes")]
    SubjectTooLong,
}

impl AcpClientPermissions {
    /// Least-privilege client grants for `prefix`, confined to `session` for
    /// prompt and cancel publishes.
    ///
    /// When `responder_inbox` is set, it is the agent connection's
    /// `custom_inbox_prefix` (no trailing `.>`): request/reply answers use
    /// `{responder_inbox}.>`.
    pub fn for_assigned_session(
        prefix: &AcpPrefix,
        session: &AcpSessionId,
        responder_inbox: Option<&str>,
    ) -> Result<Self, AcpClientPermissionsError> {
        // Stream names uppercase the prefix and replace dots with underscores.
        // Keep the accepted set injective and require a dedicated stream.
        if !prefix
            .as_str()
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        {
            return Err(AcpClientPermissionsError::InvalidPrefix);
        }

        let client_ops = AcpStream::ClientOps.stream_name(prefix);
        let responses = AcpStream::Responses.stream_name(prefix);

        let mut publish_allow = Vec::new();
        if let Some(inbox) = responder_inbox {
            let inbox = DottedNatsToken::new(inbox).map_err(|_| AcpClientPermissionsError::InvalidInbox)?;
            let inbox = inbox.as_str();
            if !inbox.starts_with("_INBOX.") {
                return Err(AcpClientPermissionsError::InvalidInbox);
            }
            publish_allow.push(format!("{inbox}.>"));
        }

        publish_allow.push(format!("$JS.API.CONSUMER.CREATE.{client_ops}"));
        publish_allow.push(format!("$JS.ACK.{responses}.>"));
        publish_allow.push(commands::PromptSubject::new(prefix, session).to_string());
        publish_allow.push(commands::CancelSubject::new(prefix, session).to_string());

        for stream in [client_ops.as_str(), responses.as_str()] {
            publish_allow.push(format!("$JS.API.STREAM.INFO.{stream}"));
            publish_allow.push(format!("$JS.API.STREAM.MSG.GET.{stream}"));
            for verb in ["CREATE", "INFO", "DELETE", "MSG.NEXT"] {
                publish_allow.push(format!("$JS.API.CONSUMER.{verb}.{stream}.>"));
            }
        }

        let subscribe_allow = vec![subscriptions::AllClientSubject::new(prefix).to_string()];

        for subject in publish_allow.iter().chain(subscribe_allow.iter()) {
            if subject.len() > MAX_SUBJECT_BYTES {
                return Err(AcpClientPermissionsError::SubjectTooLong);
            }
        }

        Ok(Self {
            publish_allow,
            subscribe_allow,
        })
    }

    pub fn publish_allow(&self) -> &[String] {
        &self.publish_allow
    }

    pub fn subscribe_allow(&self) -> &[String] {
        &self.subscribe_allow
    }
}

#[cfg(test)]
mod tests;
