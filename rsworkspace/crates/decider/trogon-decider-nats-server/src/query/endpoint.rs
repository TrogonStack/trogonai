//! The subject a query endpoint answers on.
//!
//! A query names its own protobuf service and method, so the endpoint is
//! configured with both. The principal positions stay exactly where
//! [ADR#0082](../../../../../../docs/adr/0082-bus-principal-from-subject-and-edge-proof-of-possession.md)
//! puts them for commands: after the configured prefix and before the service.

use trogon_decider_runtime::CommandPrincipal;
use trogon_identity_types::{SubjectPrincipal, SubjectPrincipalError};
use trogon_nats::{NatsToken, SubjectTokenViolationError, SubjectViolationError, validate_published_subject};

use crate::constants::{NARROWEST_TOKEN, SUBJECT_TOKEN_WILDCARD};
use crate::endpoint::SubjectPrefix;
use crate::tenant_position::TenantPosition;

/// One `{prefix}.{kind}.{id}.{service}.{method}` query endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryEndpoint {
    prefix: SubjectPrefix,
    tenant: TenantPosition,
    service: NatsToken,
    method: NatsToken,
    subscription: String,
}

impl QueryEndpoint {
    /// Binds a query method to a subject prefix and tenant position.
    ///
    /// The service and method are validated as single NATS tokens, then the
    /// whole subject is checked against ADR#0055's shape and limits. A host
    /// whose query subject is unpublishable cannot answer it, so the refusal
    /// happens at startup.
    pub fn new(
        prefix: SubjectPrefix,
        tenant: TenantPosition,
        service: impl AsRef<str>,
        method: impl AsRef<str>,
    ) -> Result<Self, QueryEndpointError> {
        let service = token("service", service)?;
        let method = token("method", method)?;
        let tokens = subscription_tokens(&prefix, tenant, &service, &method);
        let subscription = tokens.join(".");
        let narrowest = tokens
            .iter()
            .map(|token| match *token {
                SUBJECT_TOKEN_WILDCARD => NARROWEST_TOKEN,
                literal => literal,
            })
            .collect::<Vec<_>>()
            .join(".");
        validate_published_subject(&narrowest).map_err(|source| QueryEndpointError::Subject {
            subject: subscription.clone(),
            source,
        })?;

        Ok(Self {
            prefix,
            tenant,
            service,
            method,
            subscription,
        })
    }

    /// The prefix this endpoint is bound to.
    pub const fn prefix(&self) -> &SubjectPrefix {
        &self.prefix
    }

    /// Whether this endpoint's subjects lead with a tenant token.
    pub const fn tenant(&self) -> TenantPosition {
        self.tenant
    }

    /// The protobuf service this endpoint answers for.
    pub const fn service(&self) -> &NatsToken {
        &self.service
    }

    /// The protobuf method this endpoint answers for.
    pub const fn method(&self) -> &NatsToken {
        &self.method
    }

    /// The pattern this endpoint subscribes on.
    pub fn subscription(&self) -> &str {
        &self.subscription
    }

    /// Reads the principal a delivered subject names at this endpoint's
    /// principal positions.
    pub fn derive_principal(&self, subject: &str) -> Result<CommandPrincipal, QuerySubjectError> {
        let outside = || QuerySubjectError::OutsideEndpoint {
            subject: subject.to_owned(),
        };
        let mut tokens = subject.split('.');
        if self.tenant == TenantPosition::Wildcard && tokens.next().is_none_or(str::is_empty) {
            return Err(outside());
        }
        if !self
            .prefix
            .as_str()
            .split('.')
            .all(|expected| tokens.next() == Some(expected))
        {
            return Err(outside());
        }
        let (Some(kind), Some(id), Some(service), Some(method), None) = (
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
        ) else {
            return Err(outside());
        };
        if service != self.service.as_str() || method != self.method.as_str() {
            return Err(outside());
        }
        let principal = SubjectPrincipal::from_tokens(kind, id).map_err(|source| QuerySubjectError::Principal {
            subject: subject.to_owned(),
            source,
        })?;

        Ok(CommandPrincipal::new(principal.kind(), principal.principal_id()))
    }
}

fn token(role: &'static str, value: impl AsRef<str>) -> Result<NatsToken, QueryEndpointError> {
    NatsToken::new(value.as_ref()).map_err(|source| QueryEndpointError::Token {
        role,
        value: value.as_ref().to_owned(),
        source,
    })
}

fn subscription_tokens<'a>(
    prefix: &'a SubjectPrefix,
    tenant: TenantPosition,
    service: &'a NatsToken,
    method: &'a NatsToken,
) -> Vec<&'a str> {
    let tenant = match tenant {
        TenantPosition::Absent => None,
        TenantPosition::Wildcard => Some(SUBJECT_TOKEN_WILDCARD),
    };
    tenant
        .into_iter()
        .chain([
            prefix.as_str(),
            SUBJECT_TOKEN_WILDCARD,
            SUBJECT_TOKEN_WILDCARD,
            service.as_str(),
            method.as_str(),
        ])
        .collect()
}

/// Why a query endpoint cannot be bound.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum QueryEndpointError {
    /// The service or method is not one NATS subject token.
    #[error("{role} '{value}' is not a NATS subject token: {source}")]
    Token {
        role: &'static str,
        value: String,
        #[source]
        source: SubjectTokenViolationError,
    },
    /// The shortest subject the subscription matches breaks ADR#0055's shape or limits.
    #[error("query endpoint subject '{subject}' is not conformant: {source}")]
    Subject {
        subject: String,
        #[source]
        source: SubjectViolationError,
    },
}

/// Why a delivered subject names no principal this query endpoint can act for.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QuerySubjectError {
    /// The subject is not this endpoint's, so it has no principal positions.
    #[error("subject {subject:?} is not this query endpoint's subject")]
    OutsideEndpoint { subject: String },
    /// The tokens at the principal positions do not name a principal.
    #[error("subject {subject:?} does not name a principal: {source}")]
    Principal {
        subject: String,
        #[source]
        source: SubjectPrincipalError,
    },
}

#[cfg(test)]
mod tests;
