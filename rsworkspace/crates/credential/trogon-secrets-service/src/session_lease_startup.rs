//! Startup policy for Session sealing-lease issuer grants.
//!
//! The secrets service does not invent default scopes. When the operator opts
//! in, every grant is an exact [`SessionLeaseScope`]: one service principal,
//! one of `seal` or `open`, bound to one tenant account, inside a capacity that
//! bounds the live inventory. Wildcards, duplicates, foreign tenants, and an
//! enabled section with nothing to serve are refused before the issuer is
//! composed.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;

use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_std::env::ReadEnv;

use super::service_config::env_value;
use super::session_lease_access::{SessionLeaseOperation, SessionLeaseScope, SessionLeaseScopeError};
use super::session_lease_section_wire::{SessionLeaseGrantWire, SessionLeaseSectionWire};
use super::{ConfigSetting, ServiceConfigError, TenantAccount, TenantAccountError};

#[cfg(test)]
mod tests;

/// Whether the Session lease issuer is requested at startup, and with which
/// validated scopes when it is.
///
/// [`Self::Disabled`] is the default. [`Self::Enabled`] carries a non-empty,
/// capacity-bounded inventory; an enabled configuration with no grant to serve
/// cannot be represented here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionLeaseStartup {
    Disabled,
    Enabled(SessionLeaseStartupPolicy),
}

/// Validated Session lease grant inventory for one tenant.
///
/// Construction is restricted to [`SessionLeaseStartup::from_wire`]. Callers
/// that compose the issuer iterate [`Self::scopes`] and size
/// [`crate::session_lease_access::SessionLeaseGrants`] with [`Self::capacity`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionLeaseStartupPolicy {
    tenant: TenantAccount,
    capacity: NonZeroUsize,
    scopes: Vec<SessionLeaseScope>,
}

impl SessionLeaseStartupPolicy {
    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn capacity(&self) -> NonZeroUsize {
        self.capacity
    }

    /// Exact scopes to install after custody reconciliation, in configuration
    /// order. Seal and open for the same service are independent entries.
    pub fn scopes(&self) -> impl ExactSizeIterator<Item = &SessionLeaseScope> + Clone {
        self.scopes.iter()
    }
}

impl SessionLeaseStartup {
    pub(crate) fn from_wire(wire: SessionLeaseSectionWire, env: &impl ReadEnv) -> Result<Self, ServiceConfigError> {
        let enabled = match env_value(env, ConfigSetting::SessionLeaseEnabled)? {
            Some(raw) => parse_bool(ConfigSetting::SessionLeaseEnabled, &raw)?,
            None => wire.enabled.unwrap_or(false),
        };
        if !enabled {
            return Ok(Self::Disabled);
        }

        let tenant_raw = super::service_config::layered(env, ConfigSetting::SessionLeaseTenant, wire.tenant)?.ok_or(
            ServiceConfigError::Missing {
                setting: ConfigSetting::SessionLeaseTenant,
            },
        )?;
        let tenant = TenantAccount::parse(&tenant_raw)
            .map_err(|source| ServiceConfigError::SessionLease(SessionLeaseStartupError::Tenant(source)))?;

        let capacity_raw = match env_value(env, ConfigSetting::SessionLeaseCapacity)? {
            Some(raw) => Some(raw.parse().map_err(|source| ServiceConfigError::NotANumber {
                setting: ConfigSetting::SessionLeaseCapacity,
                source,
            })?),
            None => wire.capacity,
        }
        .ok_or(ServiceConfigError::Missing {
            setting: ConfigSetting::SessionLeaseCapacity,
        })?;
        let capacity = NonZeroUsize::new(capacity_raw).ok_or(ServiceConfigError::Zero {
            setting: ConfigSetting::SessionLeaseCapacity,
        })?;

        if wire.grants.is_empty() {
            return Err(ServiceConfigError::SessionLease(
                SessionLeaseStartupError::EnabledWithoutGrants,
            ));
        }
        if wire.grants.len() > capacity.get() {
            return Err(ServiceConfigError::SessionLease(
                SessionLeaseStartupError::CapacityExceeded {
                    capacity: capacity.get(),
                    grants: wire.grants.len(),
                },
            ));
        }

        let mut seen = BTreeSet::new();
        let mut scopes = Vec::with_capacity(wire.grants.len());
        for grant in wire.grants {
            let scope = decode_grant(&tenant, grant)?;
            if !seen.insert(scope.clone()) {
                return Err(ServiceConfigError::SessionLease(
                    SessionLeaseStartupError::DuplicateGrant { scope },
                ));
            }
            scopes.push(scope);
        }

        Ok(Self::Enabled(SessionLeaseStartupPolicy {
            tenant,
            capacity,
            scopes,
        }))
    }

    pub fn is_enabled(&self) -> bool {
        matches!(self, Self::Enabled(_))
    }

    pub fn policy(&self) -> Option<&SessionLeaseStartupPolicy> {
        match self {
            Self::Disabled => None,
            Self::Enabled(policy) => Some(policy),
        }
    }
}

fn decode_grant(tenant: &TenantAccount, grant: SessionLeaseGrantWire) -> Result<SessionLeaseScope, ServiceConfigError> {
    if grant.service.chars().any(|c| matches!(c, '*' | '>')) {
        return Err(ServiceConfigError::SessionLease(SessionLeaseStartupError::Wildcard));
    }
    let principal = SubjectPrincipal::from_tokens("service", &grant.service)
        .map_err(|source| ServiceConfigError::SessionLease(SessionLeaseStartupError::Principal(source)))?;
    if principal.kind() != PrincipalKind::Service {
        return Err(ServiceConfigError::SessionLease(SessionLeaseStartupError::Scope(
            SessionLeaseScopeError::NotAService,
        )));
    }
    let operation = grant
        .operation
        .parse::<SessionLeaseOperation>()
        .map_err(|source| ServiceConfigError::SessionLease(SessionLeaseStartupError::Operation(source)))?;
    SessionLeaseScope::from_fields(tenant.clone(), principal, operation)
        .map_err(|source| ServiceConfigError::SessionLease(SessionLeaseStartupError::Scope(source)))
}

fn parse_bool(setting: ConfigSetting, raw: &str) -> Result<bool, ServiceConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(ServiceConfigError::NotABoolean {
            setting,
            value: raw.to_owned(),
        }),
    }
}

/// Why a Session lease startup policy was refused.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SessionLeaseStartupError {
    #[error("session_lease.enabled requests the issuer without any grant to serve")]
    EnabledWithoutGrants,
    #[error("session_lease.capacity is {capacity}, which cannot hold {grants} explicit grants")]
    CapacityExceeded { capacity: usize, grants: usize },
    #[error("session lease grant service ids must not contain NATS wildcards")]
    Wildcard,
    #[error("session lease grant duplicates the exact scope {scope}")]
    DuplicateGrant { scope: SessionLeaseScope },
    #[error(transparent)]
    Tenant(#[from] TenantAccountError),
    #[error(transparent)]
    Principal(#[from] trogon_identity_types::SubjectPrincipalError),
    #[error(transparent)]
    Operation(#[from] super::session_lease_access::SessionLeaseOperationError),
    #[error(transparent)]
    Scope(#[from] SessionLeaseScopeError),
}
