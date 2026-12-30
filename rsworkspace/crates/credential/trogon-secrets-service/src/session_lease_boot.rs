//! Dedicated Session lease issuer boot material for the production binary.
//!
//! [`SessionLeaseStartupPolicy`] stays grants-only for programmatic startup.
//! This module loads the independently configured TLS NATS identities and the
//! private issuer curve seed the binary needs to connect and seal replies —
//! never release [`crate::ServiceConfig`] NATS settings or `release.xkey_seed`.

use std::env::VarError;
use std::fmt;
use std::path::Path;

use crate::lease_nats::{LeaseNatsError, LeaseNatsRole, layered, resolve_nats, tls_debug};
use nkeys::XKey;
use trogon_nats::NatsConfig;
use trogon_service_config::SecretReference;
use trogon_std::SecretString;
use trogon_std::env::ReadEnv;
use trogon_std::fs::ReadFile;

use super::session_lease_boot_wire::SessionLeaseBootWire;

#[cfg(feature = "connector-authority")]
mod connections;
mod constants;
pub(crate) mod identity;
#[cfg(test)]
mod tests;

use constants::XKEY_SEED_ENV;

/// Dedicated issuer and monitor NATS identities plus the private issuer xkey.
///
/// Construction is restricted to [`Self::load`]. Callers that assemble the
/// binary take [`Self::issuer_nats`], [`Self::monitor_nats`], and
/// [`Self::into_issuer_xkey`].
pub struct SessionLeaseBootConfig {
    issuer_nats: NatsConfig,
    monitor_nats: NatsConfig,
    issuer_xkey: XKey,
}

impl SessionLeaseBootConfig {
    /// Loads dedicated boot material from a TOML document, with dedicated
    /// environment overrides. Refuses shared release NATS defaults, disabled
    /// TLS, unauthenticated identities, ambiguous or shared role credentials,
    /// URL userinfo, and public-only curve keys.
    pub fn load(path: &Path, fs: &impl ReadFile, env: &impl ReadEnv) -> Result<Self, SessionLeaseBootError> {
        let document = fs
            .read_to_string(path)
            .map_err(|source| SessionLeaseBootError::ReadFile {
                path: path.display().to_string(),
                source,
            })?;
        let wire: SessionLeaseBootWire = toml::from_str(&document).map_err(|_| SessionLeaseBootError::Parse)?;
        Self::from_wire(wire, env, fs)
    }

    pub(crate) fn from_wire(
        wire: SessionLeaseBootWire,
        env: &impl ReadEnv,
        fs: &impl ReadFile,
    ) -> Result<Self, SessionLeaseBootError> {
        let issuer_nats = resolve_nats(LeaseNatsRole::Issuer, wire.issuer_nats, env)?;
        let monitor_nats = resolve_nats(LeaseNatsRole::Monitor, wire.monitor_nats, env)?;
        if identity::overlap(&issuer_nats, &monitor_nats) {
            return Err(SessionLeaseBootError::SharedCredentials);
        }
        let issuer_xkey = load_issuer_xkey(wire.xkey_seed, env, fs)?;
        Ok(Self {
            issuer_nats,
            monitor_nats,
            issuer_xkey,
        })
    }

    pub fn issuer_nats(&self) -> &NatsConfig {
        &self.issuer_nats
    }

    pub fn monitor_nats(&self) -> &NatsConfig {
        &self.monitor_nats
    }

    /// The issuer's public curve key, safe to show in diagnostics.
    pub fn issuer_public_key(&self) -> String {
        self.issuer_xkey.public_key()
    }

    /// Moves the private issuer xkey out for composition. The seed is never
    /// retained beside it.
    pub fn into_issuer_xkey(self) -> XKey {
        self.issuer_xkey
    }

    /// Splits the boot material for binary wiring without re-reading secrets.
    pub fn into_parts(self) -> (NatsConfig, NatsConfig, XKey) {
        (self.issuer_nats, self.monitor_nats, self.issuer_xkey)
    }
}

impl fmt::Debug for SessionLeaseBootConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionLeaseBootConfig")
            .field("issuer_auth", &self.issuer_nats.auth.description())
            .field("monitor_auth", &self.monitor_nats.auth.description())
            .field("issuer_tls", &tls_debug(&self.issuer_nats.tls))
            .field("monitor_tls", &tls_debug(&self.monitor_nats.tls))
            .field("issuer_public_key", &self.issuer_xkey.public_key())
            .finish()
    }
}

fn load_issuer_xkey(
    wire: Option<String>,
    env: &impl ReadEnv,
    fs: &impl ReadFile,
) -> Result<XKey, SessionLeaseBootError> {
    let raw = layered(env, XKEY_SEED_ENV, wire)?.ok_or(SessionLeaseBootError::MissingXkeySeed)?;
    let reference: SecretReference = raw
        .parse()
        .map_err(|source| SessionLeaseBootError::SecretReference { source })?;
    let seed = read_reference(&reference, env, fs)?;
    let key = XKey::from_seed(seed.as_str()).map_err(|_| SessionLeaseBootError::NotAPrivateCurveSeed)?;
    // Public-only keys parse some inputs as curve keys but cannot seal.
    key.seal(&[], &XKey::new())
        .map_err(|_| SessionLeaseBootError::NotAPrivateCurveSeed)?;
    Ok(key)
}

fn read_reference(
    reference: &SecretReference,
    env: &impl ReadEnv,
    fs: &impl ReadFile,
) -> Result<SecretString, SessionLeaseBootError> {
    let raw = match reference {
        SecretReference::Env(variable) => env.var(variable.as_str()).map_err(|error| match error {
            VarError::NotPresent => SessionLeaseBootError::XkeySeedUnset {
                variable: variable.to_string(),
            },
            VarError::NotUnicode(_) => SessionLeaseBootError::XkeySeedNotUnicode {
                variable: variable.to_string(),
            },
        })?,
        SecretReference::File(path) => {
            fs.read_to_string(path)
                .map_err(|source| SessionLeaseBootError::XkeySeedUnreadable {
                    path: path.display().to_string(),
                    source,
                })?
        }
    };
    SecretString::new(raw.trim()).map_err(|_| SessionLeaseBootError::XkeySeedEmpty {
        reference: reference.clone(),
    })
}

impl From<LeaseNatsError> for SessionLeaseBootError {
    fn from(error: LeaseNatsError) -> Self {
        match error {
            LeaseNatsError::MissingNatsUrl { role } => Self::MissingNatsUrl { role },
            LeaseNatsError::UrlUserinfo { role } => Self::UrlUserinfo { role },
            LeaseNatsError::Unauthenticated { role } => Self::Unauthenticated { role },
            LeaseNatsError::AmbiguousAuth { role } => Self::AmbiguousAuth { role },
            LeaseNatsError::UserWithoutPassword { role } => Self::UserWithoutPassword { role },
            LeaseNatsError::PasswordWithoutUser { role } => Self::PasswordWithoutUser { role },
            LeaseNatsError::SeedWithoutJwt { role } => Self::SeedWithoutJwt { role },
            LeaseNatsError::InvalidCredsLocation { role } => Self::InvalidCredsLocation { role },
            LeaseNatsError::InvalidTlsLocation { role } => Self::InvalidTlsLocation { role },
            LeaseNatsError::UnsupportedSecretScheme { role } => Self::UnsupportedSecretScheme { role },
            LeaseNatsError::IncompleteClientCertificate { role, present, missing } => {
                Self::IncompleteClientCertificate { role, present, missing }
            }
            LeaseNatsError::SecretReference { source } => Self::SecretReference { source },
            LeaseNatsError::NotUnicode { variable } => Self::NotUnicode { variable },
        }
    }
}

/// Why dedicated Session lease boot material was refused.
#[derive(Debug, thiserror::Error)]
pub enum SessionLeaseBootError {
    #[error("session lease boot file {path} could not be read")]
    ReadFile {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("session lease boot configuration is invalid")]
    Parse,
    #[error("session lease {role} NATS url is required and must not default to release settings")]
    MissingNatsUrl { role: &'static str },
    #[error("session lease {role} NATS url must not carry userinfo")]
    UrlUserinfo { role: &'static str },
    #[error("session lease {role} NATS identity must be explicitly authenticated")]
    Unauthenticated { role: &'static str },
    #[error("session lease {role} NATS authentication is ambiguous; set exactly one method")]
    AmbiguousAuth { role: &'static str },
    #[error("session lease issuer and monitor must use distinct NATS credentials")]
    SharedCredentials,
    #[error("the Session issuer and monitor must use identities separate from credential releases")]
    SharedReleaseIdentity,
    #[error("session lease {role} NATS user requires a password; user-only token fallback is refused")]
    UserWithoutPassword { role: &'static str },
    #[error("session lease {role} NATS password requires a user")]
    PasswordWithoutUser { role: &'static str },
    #[error("session lease {role} NATS seed requires a jwt")]
    SeedWithoutJwt { role: &'static str },
    #[error("session lease {role} NATS credentials location is invalid")]
    InvalidCredsLocation { role: &'static str },
    #[error("session lease {role} NATS TLS material location is invalid")]
    InvalidTlsLocation { role: &'static str },
    #[error("session lease {role} NATS secret scheme is not supported")]
    UnsupportedSecretScheme { role: &'static str },
    #[error("session lease {role} NATS client certificate is incomplete: {present} is set without {missing}")]
    IncompleteClientCertificate {
        role: &'static str,
        present: &'static str,
        missing: &'static str,
    },
    #[error("session lease issuer xkey_seed is required as env://NAME or file:///path")]
    MissingXkeySeed,
    #[error("session lease issuer xkey_seed must be env://NAME or file:///path")]
    SecretReference {
        #[source]
        source: trogon_service_config::SecretReferenceError,
    },
    #[error("session lease issuer xkey_seed names variable {variable}, which is not set")]
    XkeySeedUnset { variable: String },
    #[error("session lease issuer xkey_seed names variable {variable}, which is not valid UTF-8")]
    XkeySeedNotUnicode { variable: String },
    #[error("session lease issuer xkey_seed names file {path}, which could not be read")]
    XkeySeedUnreadable {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("session lease issuer xkey_seed names {reference}, which is empty")]
    XkeySeedEmpty { reference: SecretReference },
    #[error("session lease issuer xkey_seed must be a private curve seed")]
    NotAPrivateCurveSeed,
    #[error("session lease boot environment variable {variable} is not valid UTF-8")]
    NotUnicode { variable: String },
}
