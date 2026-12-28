use crate::constants::MAX_SUBJECT_BYTES;
use crate::routing_token::RoutingToken;
use crate::{PeerAccount, PeerCaller, PeerMethod, PeerPrincipal, PeerRoute, PeerTenant, RoutingTokenError};

#[derive(Debug, Clone)]
pub struct PeerIngress {
    account: PeerAccount,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PeerIngressError {
    #[error("peer routing subject exceeds 256 bytes")]
    SubjectTooLong,
    #[error("peer request subject is outside the configured routing contract")]
    InvalidSubject,
    #[error("peer request tenant differs from the configured account")]
    TenantMismatch,
    #[error("peer request contains an invalid principal token: {0}")]
    InvalidPrincipal(#[source] RoutingTokenError),
    #[error("peer request method is unknown")]
    UnknownMethod,
}

impl PeerIngress {
    pub fn new(account: PeerAccount) -> Self {
        Self { account }
    }

    pub fn account(&self) -> &PeerAccount {
        &self.account
    }

    /// Parse `{tenant?}peer.v1.{caller}.{service}.{method}` under the configured account.
    pub fn parse_bound(&self, subject: &str, service: &str) -> Result<(PeerPrincipal, String), PeerIngressError> {
        if subject.len() > MAX_SUBJECT_BYTES {
            return Err(PeerIngressError::SubjectTooLong);
        }
        RoutingToken::new(service).map_err(PeerIngressError::InvalidPrincipal)?;
        let parts: Vec<_> = subject.split('.').collect();
        let (tenant, caller, terminal) = match (&self.account, parts.as_slice()) {
            (PeerAccount::SharedFixture { .. }, [tenant, "peer", "v1", caller, bound, terminal])
                if *bound == service =>
            {
                let tenant = PeerTenant::new(*tenant).map_err(PeerIngressError::InvalidPrincipal)?;
                (tenant, *caller, *terminal)
            }
            (PeerAccount::TenantAccount { tenant }, ["peer", "v1", caller, bound, terminal]) if *bound == service => {
                (tenant.clone(), *caller, *terminal)
            }
            _ => return Err(PeerIngressError::InvalidSubject),
        };
        if &tenant != self.account.tenant() {
            return Err(PeerIngressError::TenantMismatch);
        }
        let caller = PeerCaller::new(caller).map_err(PeerIngressError::InvalidPrincipal)?;
        RoutingToken::new(terminal).map_err(PeerIngressError::InvalidPrincipal)?;
        Ok((PeerPrincipal::new(tenant, caller), terminal.to_owned()))
    }

    /// Render a bound service subject for an authenticated principal and method terminal.
    pub fn subject_bound(
        &self,
        principal: &PeerPrincipal,
        service: &str,
        method: &str,
    ) -> Result<String, PeerIngressError> {
        if principal.tenant() != self.account.tenant() {
            return Err(PeerIngressError::TenantMismatch);
        }
        RoutingToken::new(service).map_err(PeerIngressError::InvalidPrincipal)?;
        RoutingToken::new(method).map_err(PeerIngressError::InvalidPrincipal)?;
        let caller = principal.caller().as_str();
        let subject = match &self.account {
            PeerAccount::SharedFixture { tenant } => {
                format!("{}.peer.v1.{caller}.{service}.{method}", tenant.as_str())
            }
            PeerAccount::TenantAccount { .. } => format!("peer.v1.{caller}.{service}.{method}"),
        };
        if subject.len() > MAX_SUBJECT_BYTES {
            return Err(PeerIngressError::SubjectTooLong);
        }
        Ok(subject)
    }

    pub fn parse(&self, subject: &str) -> Result<PeerRoute, PeerIngressError> {
        let (principal, terminal) = self.parse_bound(subject, crate::constants::RPC_SERVICE_NAME)?;
        let method = PeerMethod::from_terminal(&terminal).ok_or(PeerIngressError::UnknownMethod)?;
        Ok(PeerRoute::new(principal, method))
    }

    pub fn subject(&self, route: &PeerRoute) -> Result<String, PeerIngressError> {
        self.subject_bound(
            route.principal(),
            crate::constants::RPC_SERVICE_NAME,
            route.method().as_str(),
        )
    }
}
