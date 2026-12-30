use std::fmt;

use trogon_identity_types::{SubjectPrincipal, SubjectPrincipalError};
use trogon_nats::{SubjectViolationError, validate_published_subject};

use super::{McpRole, PeerSubject, method_from_suffix, method_suffix};
use crate::{McpPeerId, McpPeerIdError, McpPrefix};
use PrincipalPeerSubjectError::{InvalidMethod, InvalidRoute};

/// An MCP route with a fixed caller position (draft ADR 0087).
/// The broker must separately confine publishers to their own principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrincipalPeerSubject {
    wire: String,
    role: McpRole,
    peer_id: McpPeerId,
    caller: SubjectPrincipal,
    method: String,
}

impl PrincipalPeerSubject {
    pub fn for_method(
        prefix: &McpPrefix,
        role: McpRole,
        peer_id: &McpPeerId,
        caller: &SubjectPrincipal,
        method: &str,
    ) -> Result<Self, PrincipalPeerSubjectError> {
        let suffix = method_suffix(method).map_err(|_| PrincipalPeerSubjectError::InvalidMethod)?;
        let wire = PeerSubject::new(prefix, role, peer_id, format!("{caller}.{suffix}")).to_string();
        validate_published_subject(&wire)?;
        Ok(Self {
            wire,
            role,
            peer_id: peer_id.clone(),
            caller: caller.clone(),
            method: method.to_owned(),
        })
    }

    pub fn parse(prefix: &McpPrefix, subject: &str) -> Result<Self, PrincipalPeerSubjectError> {
        validate_published_subject(subject)?;
        let route = subject
            .strip_prefix(prefix.as_str())
            .and_then(|rest| rest.strip_prefix(".v1."))
            .ok_or(InvalidRoute)?;
        let mut parts = route.splitn(5, '.');
        let role = match parts.next() {
            Some("server") => McpRole::Server,
            Some("client") => McpRole::Client,
            _ => return Err(InvalidRoute),
        };
        let peer_id = McpPeerId::new(parts.next().ok_or(InvalidRoute)?)?;
        let kind = parts.next().ok_or(InvalidRoute)?;
        let id = parts.next().ok_or(InvalidRoute)?;
        let caller = SubjectPrincipal::from_tokens(kind, id)?;
        let suffix = parts.next().ok_or(InvalidRoute)?;
        let method = method_from_suffix(suffix).map_err(|_| InvalidMethod)?;
        // Escaping a known method would give one operation two broker permission paths.
        if method_suffix(&method).map_err(|_| InvalidMethod)? != suffix {
            return Err(InvalidMethod);
        }
        Ok(Self {
            wire: subject.to_owned(),
            role,
            peer_id,
            caller,
            method,
        })
    }

    pub const fn role(&self) -> McpRole {
        self.role
    }

    pub fn peer_id(&self) -> &McpPeerId {
        &self.peer_id
    }

    pub fn caller(&self) -> &SubjectPrincipal {
        &self.caller
    }

    pub fn method(&self) -> &str {
        &self.method
    }
}

impl fmt::Display for PrincipalPeerSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.wire)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PrincipalPeerSubjectError {
    #[error("invalid published MCP subject")]
    InvalidSubject(#[from] SubjectViolationError),
    #[error("expected the configured MCP prefix followed by v1, role, peer, principal and method")]
    InvalidRoute,
    #[error("invalid MCP peer")]
    InvalidPeer(#[from] McpPeerIdError),
    #[error("invalid MCP caller principal")]
    InvalidCaller(#[from] SubjectPrincipalError),
    #[error("invalid or noncanonical MCP method suffix")]
    InvalidMethod,
}

#[cfg(test)]
mod tests;
