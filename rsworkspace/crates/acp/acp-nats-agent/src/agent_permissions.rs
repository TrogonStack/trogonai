//! NATS grants for a text-only ACP handoff responder.
//!
//! The COMMANDS durable consumes an entire prefix. Assign one preprovisioned
//! prefix to each Session and check the decoded Session ID before inference.
//! Replies, cancellations and updates are restricted to that Session.

use acp_nats::jetstream::consumers::COMMANDS_CONSUMER_DURABLE;
use acp_nats::nats::subscriptions::{AllAgentExtSubject, GlobalAllSubject};
use acp_nats::nats::{AcpStream, client_ops, responses};
use acp_nats::{AcpPrefix, AcpSessionId, ResponseSubject};

use trogon_nats::DottedNatsToken;

use crate::constants::MAX_SUBJECT_BYTES;

/// Publish and subscribe allow-lists for one assigned agent connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPermissions {
    publish_allow: Vec<String>,
    subscribe_allow: Vec<String>,
    inbox_prefix: String,
}

/// Invalid routing scope for an assigned responder.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentPermissionsError {
    #[error("expected a dedicated lowercase ACP prefix with letters, digits, underscores or hyphens")]
    InvalidPrefix,
    #[error("expected _INBOX followed by a private NATS partition")]
    InvalidInbox,
    #[error("agent subject exceeds {MAX_SUBJECT_BYTES} bytes")]
    SubjectTooLong,
}

impl AgentPermissions {
    /// Text-only grants for [`crate::AgentSideNatsConnection::with_jetstream_gated_until`]
    /// on `prefix`, confined to `session` where the subject grammar allows it.
    ///
    /// `inbox_prefix` is the connection's `custom_inbox_prefix` (no trailing
    /// `.>`): JetStream API replies and client request/reply use
    /// `{inbox_prefix}.>`.
    pub fn for_assigned_session(
        prefix: &AcpPrefix,
        session: &AcpSessionId,
        inbox_prefix: &str,
    ) -> Result<Self, AgentPermissionsError> {
        // Stream names uppercase the prefix and replace dots with underscores.
        // Keep the accepted set injective and require a dedicated stream.
        if !prefix
            .as_str()
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        {
            return Err(AgentPermissionsError::InvalidPrefix);
        }
        let inbox_prefix = DottedNatsToken::new(inbox_prefix).map_err(|_| AgentPermissionsError::InvalidInbox)?;
        let inbox_prefix = inbox_prefix.as_str();
        if !inbox_prefix.starts_with("_INBOX.") {
            return Err(AgentPermissionsError::InvalidInbox);
        }
        let commands = AcpStream::Commands.stream_name(prefix);
        let subscribe_allow = vec![
            GlobalAllSubject::new(prefix).to_string(),
            AllAgentExtSubject::new(prefix).to_string(),
            format!("{inbox_prefix}.>"),
        ];
        let publish_allow = vec![
            ResponseSubject::new(prefix, session).to_string(),
            responses::CancelledSubject::new(prefix, session).to_string(),
            client_ops::SessionUpdateSubject::new(prefix, session).to_string(),
            format!("$JS.API.STREAM.INFO.{commands}"),
            format!("$JS.API.CONSUMER.CREATE.{commands}.{COMMANDS_CONSUMER_DURABLE}"),
            format!("$JS.API.CONSUMER.INFO.{commands}.{COMMANDS_CONSUMER_DURABLE}"),
            format!("$JS.API.CONSUMER.MSG.NEXT.{commands}.{COMMANDS_CONSUMER_DURABLE}"),
            format!("$JS.ACK.{commands}.{COMMANDS_CONSUMER_DURABLE}.>"),
        ];

        for subject in publish_allow.iter().chain(subscribe_allow.iter()) {
            if subject.len() > MAX_SUBJECT_BYTES {
                return Err(AgentPermissionsError::SubjectTooLong);
            }
        }

        Ok(Self {
            publish_allow,
            subscribe_allow,
            inbox_prefix: inbox_prefix.to_owned(),
        })
    }

    /// Same grants as [`Self::for_assigned_session`], plus publish of
    /// [`client_ops::ElicitationCreateSubject`] for this Session.
    pub fn for_assigned_session_with_elicitation(
        prefix: &AcpPrefix,
        session: &AcpSessionId,
        inbox_prefix: &str,
    ) -> Result<Self, AgentPermissionsError> {
        let mut grants = Self::for_assigned_session(prefix, session, inbox_prefix)?;
        let elicitation = client_ops::ElicitationCreateSubject::new(prefix, session).to_string();
        if elicitation.len() > MAX_SUBJECT_BYTES {
            return Err(AgentPermissionsError::SubjectTooLong);
        }
        grants.publish_allow.push(elicitation);
        Ok(grants)
    }

    pub fn publish_allow(&self) -> &[String] {
        &self.publish_allow
    }

    pub fn subscribe_allow(&self) -> &[String] {
        &self.subscribe_allow
    }

    /// Inbox partition the connection must set as `custom_inbox_prefix`.
    pub fn inbox_prefix(&self) -> &str {
        &self.inbox_prefix
    }
}

#[cfg(test)]
mod tests;
