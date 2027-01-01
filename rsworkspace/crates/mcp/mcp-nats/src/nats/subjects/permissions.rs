use std::fmt;

use trogon_identity_types::SubjectPrincipal;
use trogon_nats::{
    DottedNatsToken, SubjectTokenViolationError, SubjectViolationError, validate_binding_version,
    validate_published_subject,
};

use super::McpRole;
use crate::McpPrefix;

/// Publish grant for one MCP caller: `{prefix}.v1.server.*.{kind}.{id}.>`.
/// The broker must separately confine publishers to their own principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerServerPublishSubject {
    wire: String,
}

impl CallerServerPublishSubject {
    pub fn new(prefix: &McpPrefix, caller: &SubjectPrincipal) -> Result<Self, CallerGrantSubjectError> {
        Ok(Self {
            wire: mcp_caller_pattern(prefix, McpRole::Server, caller)?,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.wire
    }
}

impl fmt::Display for CallerServerPublishSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.wire)
    }
}

/// Subscribe grant for one MCP caller: `{prefix}.v1.client.*.{kind}.{id}.>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerClientSubscribeSubject {
    wire: String,
}

impl CallerClientSubscribeSubject {
    pub fn new(prefix: &McpPrefix, caller: &SubjectPrincipal) -> Result<Self, CallerGrantSubjectError> {
        Ok(Self {
            wire: mcp_caller_pattern(prefix, McpRole::Client, caller)?,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.wire
    }
}

impl fmt::Display for CallerClientSubscribeSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.wire)
    }
}

impl super::markers::Subscribable for CallerClientSubscribeSubject {}

/// Reply subscription for one MCP caller: `_INBOX.{kind}.{id}.>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerInboxSubscribeSubject {
    wire: String,
}

impl CallerInboxSubscribeSubject {
    pub fn new(caller: &SubjectPrincipal) -> Self {
        Self {
            wire: format!("_INBOX.{caller}.>"),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.wire
    }
}

impl fmt::Display for CallerInboxSubscribeSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.wire)
    }
}

impl super::markers::Subscribable for CallerInboxSubscribeSubject {}

/// Inbox prefix a minted MCP caller uses for replies: `_INBOX.{kind}.{id}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerInboxPrefix {
    token: DottedNatsToken,
}

impl CallerInboxPrefix {
    pub fn new(caller: &SubjectPrincipal) -> Result<Self, CallerGrantSubjectError> {
        Ok(Self {
            token: DottedNatsToken::new(format!("_INBOX.{caller}"))?,
        })
    }

    pub fn as_str(&self) -> &str {
        self.token.as_str()
    }

    pub fn as_dotted_token(&self) -> &DottedNatsToken {
        &self.token
    }
}

impl fmt::Display for CallerInboxPrefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CallerGrantSubjectError {
    #[error("invalid MCP caller grant pattern")]
    InvalidPattern(#[from] SubjectViolationError),
    #[error("invalid MCP caller inbox prefix")]
    InvalidInboxPrefix(#[from] SubjectTokenViolationError),
}

fn mcp_caller_pattern(
    prefix: &McpPrefix,
    role: McpRole,
    caller: &SubjectPrincipal,
) -> Result<String, CallerGrantSubjectError> {
    let wire = format!("{}.v1.{}.*.{caller}.>", prefix.as_str(), role.as_str());
    validate_binding_version(&wire, prefix.as_str())?;
    validate_published_subject(&concrete_grant_subject(&wire))?;
    Ok(wire)
}

fn concrete_grant_subject(pattern: &str) -> String {
    pattern
        .split('.')
        .map(|token| match token {
            "*" | ">" => "x",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(".")
}

#[cfg(test)]
mod tests;
