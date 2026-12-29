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
mod tests {
    use super::*;

    fn prefix() -> AcpPrefix {
        AcpPrefix::new("checkout_reviewer").unwrap()
    }

    fn session() -> AcpSessionId {
        AcpSessionId::new("session-remy").unwrap()
    }

    #[test]
    fn assigned_session_grants_name_one_session_and_prefix_commands() {
        let grants =
            AgentPermissions::for_assigned_session(&prefix(), &session(), "_INBOX.demo.acp.checkout_reviewer").unwrap();

        assert_eq!(grants.inbox_prefix(), "_INBOX.demo.acp.checkout_reviewer");
        assert!(
            grants
                .publish_allow()
                .contains(&"checkout_reviewer.v1.session.session-remy.agent.response".to_owned())
        );
        assert!(
            grants
                .publish_allow()
                .contains(&"checkout_reviewer.v1.session.session-remy.client.session.update".to_owned())
        );
        assert!(grants.publish_allow().iter().all(|subject| {
            !subject.contains("session-other")
                && !subject.contains("checkout_lead")
                && !subject.starts_with("$KV.")
                && !subject.contains("STREAM.CREATE")
                && !subject.contains("STREAM.UPDATE")
                && subject != "_INBOX.>"
                && subject != ">"
        }));
        assert!(
            grants
                .publish_allow()
                .contains(&"$JS.API.STREAM.INFO.CHECKOUT_REVIEWER_COMMANDS".to_owned())
        );
        assert!(
            grants
                .publish_allow()
                .contains(&"$JS.API.CONSUMER.MSG.NEXT.CHECKOUT_REVIEWER_COMMANDS.AGENT_COMMANDS".to_owned())
        );
        assert!(
            grants
                .subscribe_allow()
                .contains(&"checkout_reviewer.v1.global.agent.>".to_owned())
        );
        assert!(
            grants
                .subscribe_allow()
                .contains(&"checkout_reviewer.v1.session.*.agent.ext.>".to_owned())
        );
        assert!(
            grants
                .subscribe_allow()
                .contains(&"_INBOX.demo.acp.checkout_reviewer.>".to_owned())
        );
        assert!(!grants.subscribe_allow().iter().any(|subject| subject == "_INBOX.>"));
    }

    #[test]
    fn assigned_session_rejects_broad_or_malformed_inboxes() {
        for name in [
            "",
            "inbox.demo",
            "_INBOX",
            "_INBOX.>",
            "_INBOX.a.*",
            "_INBOX.a..b",
            "_INBOX.a b",
            "_INBOX.a.",
        ] {
            assert_eq!(
                AgentPermissions::for_assigned_session(&prefix(), &session(), name).unwrap_err(),
                AgentPermissionsError::InvalidInbox
            );
        }
    }

    #[test]
    fn rejects_prefix_aliases_for_the_same_commands_stream() {
        for name in ["checkout.reviewer", "CHECKOUT_REVIEWER"] {
            let alias = AcpPrefix::new(name).unwrap();
            assert_eq!(
                AcpStream::Commands.stream_name(&alias),
                AcpStream::Commands.stream_name(&prefix())
            );
            assert_eq!(
                AgentPermissions::for_assigned_session(&alias, &session(), "_INBOX.demo.acp").unwrap_err(),
                AgentPermissionsError::InvalidPrefix
            );
        }
    }
}
