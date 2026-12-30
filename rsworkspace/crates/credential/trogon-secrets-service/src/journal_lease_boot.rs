//! Dedicated journal lease issuer boot material for the production binary.
//!
//! Loads independently configured TLS NATS identities, private issuer curve
//! seeds, and exact runtime service grants for the two complementary managed
//! journal stores. The authorized [`TenantAccount`] comes from the existing
//! Session lease policy; this module never invents a tenant or inherits
//! release / Session NATS settings or xkeys.

use std::fmt;
use std::path::Path;

use nkeys::XKey;
use trogon_key_custody::journal_generation::JournalStore;
use trogon_nats::NatsConfig;
use trogon_std::env::ReadEnv;
use trogon_std::fs::ReadFile;

use crate::TenantAccount;
use crate::journal_lease_issuer::JournalLeaseInventory;

#[cfg(feature = "connector-authority")]
mod connections;
mod constants;
mod grants;
mod identity;
#[cfg(test)]
mod tests;
mod wire;
mod xkey;

use crate::lease_nats::{LeaseNatsError, LeaseNatsRole, resolve_nats, tls_debug};
use constants::{PRIMARY_CAPACITY_ENV, PRIMARY_XKEY_SEED_ENV, RECOVERY_CAPACITY_ENV, RECOVERY_XKEY_SEED_ENV};
use wire::{JournalLeaseBootWire, JournalLeaseStoreWire};
use xkey::load_issuer_xkey;

#[cfg(feature = "connector-authority")]
pub use connections::{JournalLeaseBootConnections, JournalLeaseStoreConnections};

/// Dedicated issue, monitor, and history identities plus the private issuer
/// xkey and exact inventory for one managed journal store.
pub(crate) struct JournalLeaseStoreBoot {
    store: JournalStore,
    issuer_nats: NatsConfig,
    monitor_nats: NatsConfig,
    history_nats: NatsConfig,
    issuer_xkey: XKey,
    inventory: JournalLeaseInventory,
}

/// Dedicated boot material for both complementary managed journal stores.
///
/// Construction is restricted to [`Self::load`]. Callers that assemble the
/// binary take [`Self::connect`] (under `connector-authority`) after proving
/// separation from release and Session identities.
pub struct JournalLeaseBootConfig {
    primary: JournalLeaseStoreBoot,
    recoveries: JournalLeaseStoreBoot,
}

impl JournalLeaseBootConfig {
    /// Loads dedicated boot material from a TOML document for the authorized
    /// Session-policy tenant. Refuses shared release or Session defaults,
    /// disabled TLS, unauthenticated identities, ambiguous or shared role
    /// credentials, URL userinfo, public-only curve keys, and grant lists that
    /// are empty, oversized, duplicated, or wildcards.
    pub fn load(
        path: &Path,
        tenant: &TenantAccount,
        fs: &impl ReadFile,
        env: &impl ReadEnv,
    ) -> Result<Self, JournalLeaseBootError> {
        let document = fs
            .read_to_string(path)
            .map_err(|source| JournalLeaseBootError::ReadFile {
                path: path.display().to_string(),
                source,
            })?;
        let wire: JournalLeaseBootWire = toml::from_str(&document).map_err(|_| JournalLeaseBootError::Parse)?;
        Self::from_wire(wire, tenant, env, fs)
    }

    pub(crate) fn from_wire(
        wire: JournalLeaseBootWire,
        tenant: &TenantAccount,
        env: &impl ReadEnv,
        fs: &impl ReadFile,
    ) -> Result<Self, JournalLeaseBootError> {
        let primary = JournalLeaseStoreBoot::from_wire(
            JournalStore::PrimaryCompletions,
            wire.primary_completions,
            tenant,
            env,
            fs,
        )?;
        let recoveries =
            JournalLeaseStoreBoot::from_wire(JournalStore::SenderRecoveries, wire.sender_recoveries, tenant, env, fs)?;
        identity::require_distinct_boot_roles(&primary, &recoveries)?;
        Ok(Self { primary, recoveries })
    }

    pub fn primary_public_key(&self) -> String {
        self.primary.issuer_xkey.public_key()
    }

    pub fn recovery_public_key(&self) -> String {
        self.recoveries.issuer_xkey.public_key()
    }

    pub fn primary_issuer_nats(&self) -> &NatsConfig {
        &self.primary.issuer_nats
    }

    pub fn primary_monitor_nats(&self) -> &NatsConfig {
        &self.primary.monitor_nats
    }

    pub fn primary_history_nats(&self) -> &NatsConfig {
        &self.primary.history_nats
    }

    pub fn recovery_issuer_nats(&self) -> &NatsConfig {
        &self.recoveries.issuer_nats
    }

    pub fn recovery_monitor_nats(&self) -> &NatsConfig {
        &self.recoveries.monitor_nats
    }

    pub fn recovery_history_nats(&self) -> &NatsConfig {
        &self.recoveries.history_nats
    }
}

impl JournalLeaseStoreBoot {
    fn from_wire(
        store: JournalStore,
        wire: JournalLeaseStoreWire,
        tenant: &TenantAccount,
        env: &impl ReadEnv,
        fs: &impl ReadFile,
    ) -> Result<Self, JournalLeaseBootError> {
        let (capacity_env, xkey_env, issuer_role, monitor_role, history_role) = match store {
            JournalStore::PrimaryCompletions => (
                PRIMARY_CAPACITY_ENV,
                PRIMARY_XKEY_SEED_ENV,
                LeaseNatsRole::PrimaryIssuer,
                LeaseNatsRole::PrimaryMonitor,
                LeaseNatsRole::PrimaryHistory,
            ),
            JournalStore::SenderRecoveries => (
                RECOVERY_CAPACITY_ENV,
                RECOVERY_XKEY_SEED_ENV,
                LeaseNatsRole::RecoveryIssuer,
                LeaseNatsRole::RecoveryMonitor,
                LeaseNatsRole::RecoveryHistory,
            ),
        };
        let issuer_nats = resolve_nats(issuer_role, wire.issuer_nats, env)?;
        let monitor_nats = resolve_nats(monitor_role, wire.monitor_nats, env)?;
        let history_nats = resolve_nats(history_role, wire.history_nats, env)?;
        let issuer_xkey = load_issuer_xkey(store.as_str(), xkey_env, wire.xkey_seed, env, fs)?;
        let inventory = grants::inventory_for_store(tenant, store, capacity_env, wire.capacity, wire.grants, env)?;
        Ok(Self {
            store,
            issuer_nats,
            monitor_nats,
            history_nats,
            issuer_xkey,
            inventory,
        })
    }
}

impl fmt::Debug for JournalLeaseBootConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JournalLeaseBootConfig")
            .field("primary_issuer_auth", &self.primary.issuer_nats.auth.description())
            .field("primary_monitor_auth", &self.primary.monitor_nats.auth.description())
            .field("primary_history_auth", &self.primary.history_nats.auth.description())
            .field("primary_issuer_tls", &tls_debug(&self.primary.issuer_nats.tls))
            .field("primary_monitor_tls", &tls_debug(&self.primary.monitor_nats.tls))
            .field("primary_history_tls", &tls_debug(&self.primary.history_nats.tls))
            .field("primary_public_key", &self.primary.issuer_xkey.public_key())
            .field("recovery_issuer_auth", &self.recoveries.issuer_nats.auth.description())
            .field(
                "recovery_monitor_auth",
                &self.recoveries.monitor_nats.auth.description(),
            )
            .field(
                "recovery_history_auth",
                &self.recoveries.history_nats.auth.description(),
            )
            .field("recovery_issuer_tls", &tls_debug(&self.recoveries.issuer_nats.tls))
            .field("recovery_monitor_tls", &tls_debug(&self.recoveries.monitor_nats.tls))
            .field("recovery_history_tls", &tls_debug(&self.recoveries.history_nats.tls))
            .field("recovery_public_key", &self.recoveries.issuer_xkey.public_key())
            .finish()
    }
}

/// Why dedicated journal lease boot material was refused.
#[derive(Debug, thiserror::Error)]
pub enum JournalLeaseBootError {
    #[error("journal lease boot file {path} could not be read")]
    ReadFile {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("journal lease boot configuration is invalid")]
    Parse,
    #[error("journal lease {0}")]
    Nats(#[from] LeaseNatsError),
    #[error("journal lease issue, monitor, and history identities must use distinct NATS credentials")]
    SharedCredentials,
    #[error("the journal issuers must use identities separate from credential releases")]
    SharedReleaseIdentity,
    #[error("the journal issuers must use identities separate from Session lease boot")]
    SharedSessionIdentity,
    #[error("the journal issuer xkeys must be distinct from the release sealer")]
    SharedReleaseXkey,
    #[error("the journal issuer xkeys must be distinct from the Session issuer")]
    SharedSessionXkey,
    #[error("the primary and recovery journal issuers must use distinct xkeys")]
    SharedJournalXkey,
    #[error("journal lease {role} xkey_seed is required as env://NAME or file:///path")]
    MissingXkeySeed { role: &'static str },
    #[error("journal lease {role} secret must be env://NAME or file:///path")]
    SecretReference {
        role: &'static str,
        #[source]
        source: trogon_service_config::SecretReferenceError,
    },
    #[error("journal lease {role} xkey_seed names variable {variable}, which is not set")]
    XkeySeedUnset { role: &'static str, variable: String },
    #[error("journal lease {role} xkey_seed names variable {variable}, which is not valid UTF-8")]
    XkeySeedNotUnicode { role: &'static str, variable: String },
    #[error("journal lease {role} xkey_seed names file {path}, which could not be read")]
    XkeySeedUnreadable {
        role: &'static str,
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("journal lease {role} xkey_seed names {reference}, which is empty")]
    XkeySeedEmpty {
        role: &'static str,
        reference: trogon_service_config::SecretReference,
    },
    #[error("journal lease {role} xkey_seed must be a private curve seed")]
    NotAPrivateCurveSeed { role: &'static str },
    #[error("journal lease {store} capacity is required and must be a positive integer")]
    MissingCapacity { store: &'static str },
    #[error("journal lease {store} capacity is required and must be a positive integer")]
    InvalidCapacity { store: &'static str },
    #[error("journal lease {store} requests the issuer without any grant to serve")]
    EnabledWithoutGrants { store: &'static str },
    #[error("journal lease {store} capacity is {capacity}, which cannot hold {grants} explicit grants")]
    CapacityExceeded {
        store: &'static str,
        capacity: usize,
        grants: usize,
    },
    #[error("journal lease {store} grant service ids must not contain NATS wildcards")]
    Wildcard { store: &'static str },
    #[error("journal lease {store} has a duplicate service and operation grant")]
    DuplicateGrant { store: &'static str },
    #[error("journal lease {store} grant service principal is invalid")]
    InvalidPrincipal { store: &'static str },
    #[error("journal lease {store} grant operation must be seal or open")]
    InvalidOperation { store: &'static str },
    #[error("journal lease {store} grant does not match the authorized tenant and store")]
    GrantScope { store: &'static str },
    #[error("journal lease {role} could not connect to NATS")]
    Connect { role: &'static str },
}
