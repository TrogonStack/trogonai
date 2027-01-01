use trogon_identity_types::{SubjectPrincipal, SubjectPrincipalError};
use trogon_nats::{SubjectViolationError, validate_published_subject};

/// Reply inbox confined to one principal, matching `_INBOX.{kind}.{id}.>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrincipalReplyInbox {
    wire: String,
    caller: SubjectPrincipal,
}

impl PrincipalReplyInbox {
    pub fn parse(subject: &str) -> Result<Self, PrincipalReplyInboxError> {
        validate_published_subject(subject)?;
        let mut parts = subject.split('.');
        if parts.next() != Some("_INBOX") {
            return Err(PrincipalReplyInboxError::InvalidInbox);
        }
        let kind = parts.next().ok_or(PrincipalReplyInboxError::InvalidInbox)?;
        let id = parts.next().ok_or(PrincipalReplyInboxError::InvalidInbox)?;
        let caller = SubjectPrincipal::from_tokens(kind, id)?;
        if parts.next().is_none() {
            return Err(PrincipalReplyInboxError::InvalidInbox);
        }
        Ok(Self {
            wire: subject.to_owned(),
            caller,
        })
    }

    pub fn confined_to(subject: &str, caller: &SubjectPrincipal) -> bool {
        Self::parse(subject).is_ok_and(|inbox| inbox.caller == *caller)
    }

    pub fn caller(&self) -> &SubjectPrincipal {
        &self.caller
    }

    pub fn as_str(&self) -> &str {
        &self.wire
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PrincipalReplyInboxError {
    #[error("invalid published reply inbox")]
    InvalidSubject(#[from] SubjectViolationError),
    #[error("expected a principal-confined reply inbox")]
    InvalidInbox,
    #[error("invalid reply inbox principal")]
    InvalidCaller(#[from] SubjectPrincipalError),
}

#[cfg(test)]
mod tests;
