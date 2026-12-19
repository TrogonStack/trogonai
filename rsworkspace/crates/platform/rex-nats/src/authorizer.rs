//! Method-and-target authorization.
//!
//! NATS subject permissions are the first authorization layer. This trait is
//! the second, mandatory layer inside the adapter: it decides from the
//! subject-derived principal, the method, and the extracted target before the
//! request payload is decoded. Input and screen reads are denied unless the
//! principal has an explicit grant for that method and target.

use trogon_identity_types::SubjectPrincipal;

use crate::subjects::{AdapterMethod, BlockKey, SessionKey, SubjectError, SubjectTarget, WindowKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Decision {
    Allow,
    Deny,
}

impl Decision {
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// The authorization surface for one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthorizationRequest<'a> {
    pub principal: &'a SubjectPrincipal,
    pub method: AdapterMethod,
    pub target: &'a SubjectTarget,
}

/// Decides whether a subject-derived principal may invoke a method on a target.
///
/// Implementations must be deterministic and side-effect free. They are called
/// after subject parsing and before payload decoding, so an implementation
/// that needs projection state must treat a missing or resyncing projection as
/// deny for sensitive methods.
pub trait Authorizer: Send + Sync {
    fn decide(&self, request: AuthorizationRequest<'_>) -> Decision;

    /// Decides a block-targeted sensitive request after the payload supplied
    /// the session it claims. Implementations may use a grant on that session.
    fn decide_with_session(&self, request: AuthorizationRequest<'_>, _session: &SessionKey) -> Decision {
        self.decide(request)
    }

    /// Whether admission should defer a sensitive block request to the
    /// post-decode session check instead of rejecting it immediately.
    fn defers_to_session(&self, _request: AuthorizationRequest<'_>) -> bool {
        false
    }
}

/// One explicit grant. Grants are exact: a session grant does not imply a
/// block grant, because a block-targeted subject does not carry its session.
/// A production authorizer can resolve block membership from the projection
/// and apply a broader policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub principal: SubjectPrincipal,
    pub method: AdapterMethod,
    pub target: SubjectTarget,
}

impl Grant {
    pub fn new(principal: SubjectPrincipal, method: AdapterMethod, target: SubjectTarget) -> Self {
        Self {
            principal,
            method,
            target,
        }
    }

    pub fn parse(principal: &str, method: &str, target: &str) -> Result<Self, GrantParseError> {
        let (kind, id) = principal.split_once('.').ok_or(GrantParseError::PrincipalFormat)?;
        let principal = SubjectPrincipal::from_tokens(kind, id).map_err(GrantParseError::Principal)?;
        let method = AdapterMethod::parse(method).map_err(GrantParseError::Method)?;
        let target = parse_target(target)?;
        Ok(Self {
            principal,
            method,
            target,
        })
    }

    fn permits(&self, request: &AuthorizationRequest<'_>) -> bool {
        self.principal == *request.principal && self.method == request.method && self.target == *request.target
    }
}

fn parse_target(value: &str) -> Result<SubjectTarget, GrantParseError> {
    if value == "host" {
        return Ok(SubjectTarget::Host);
    }
    if let Some(key) = value.strip_prefix("session.") {
        return SessionKey::new(key)
            .map(SubjectTarget::Session)
            .map_err(GrantParseError::Target);
    }
    if let Some(key) = value.strip_prefix("window.") {
        return WindowKey::new(key)
            .map(SubjectTarget::Window)
            .map_err(GrantParseError::Target);
    }
    if let Some(key) = value.strip_prefix("block.") {
        return BlockKey::new(key)
            .map(SubjectTarget::Block)
            .map_err(GrantParseError::Target);
    }
    Err(GrantParseError::TargetFormat)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GrantParseError {
    #[error("grant principal must use '<kind>.<id>' form")]
    PrincipalFormat,
    #[error("invalid grant principal: {0}")]
    Principal(#[source] trogon_identity_types::SubjectPrincipalError),
    #[error("invalid grant method: {0}")]
    Method(#[source] SubjectError),
    #[error("grant target must be host, session.<key>, window.<key>, or block.<key>")]
    TargetFormat,
    #[error("invalid grant target: {0}")]
    Target(#[source] SubjectError),
}

/// A small explicit grant set for tests and simple deployments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrantSet {
    grants: Vec<Grant>,
}

impl GrantSet {
    pub fn new(grants: Vec<Grant>) -> Self {
        Self { grants }
    }

    pub fn permits(&self, request: &AuthorizationRequest<'_>) -> bool {
        self.grants.iter().any(|grant| grant.permits(request))
    }

    fn permits_session(&self, principal: &SubjectPrincipal, method: AdapterMethod, session: &SessionKey) -> bool {
        self.grants.iter().any(|grant| {
            grant.principal == *principal
                && grant.method == method
                && matches!(&grant.target, SubjectTarget::Session(granted) if granted == session)
        })
    }

    fn has_session_grant(&self, principal: &SubjectPrincipal, method: AdapterMethod) -> bool {
        self.grants.iter().any(|grant| {
            grant.principal == *principal && grant.method == method && matches!(grant.target, SubjectTarget::Session(_))
        })
    }
}

/// Default policy: non-sensitive methods are allowed once NATS admission has
/// succeeded; sensitive methods require an exact grant.
#[derive(Clone, Debug, Default)]
pub struct DefaultAuthorizer {
    grants: GrantSet,
}

impl DefaultAuthorizer {
    pub fn new(grants: GrantSet) -> Self {
        Self { grants }
    }
}

impl Authorizer for DefaultAuthorizer {
    fn decide(&self, request: AuthorizationRequest<'_>) -> Decision {
        if !request.method.is_sensitive() || self.grants.permits(&request) {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }

    fn decide_with_session(&self, request: AuthorizationRequest<'_>, session: &SessionKey) -> Decision {
        if self.decide(request).is_allowed()
            || (request.method.is_sensitive()
                && matches!(request.target, SubjectTarget::Block(_))
                && self.grants.permits_session(request.principal, request.method, session))
        {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }

    fn defers_to_session(&self, request: AuthorizationRequest<'_>) -> bool {
        request.method.is_sensitive()
            && matches!(request.target, SubjectTarget::Block(_))
            && !self.grants.permits(&request)
            && self.grants.has_session_grant(request.principal, request.method)
    }
}

/// Safe stub used by the foundation binary. It denies every operation.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllAuthorizer;

impl Authorizer for DenyAllAuthorizer {
    fn decide(&self, _request: AuthorizationRequest<'_>) -> Decision {
        Decision::Deny
    }
}

#[cfg(test)]
mod tests;
