//! Dedicated Session lease issuer boot material for the production binary.
//!
//! [`SessionLeaseStartupPolicy`] stays grants-only for programmatic startup.
//! This module loads the independently configured TLS NATS identities and the
//! private issuer curve seed the binary needs to connect and seal replies —
//! never release [`crate::ServiceConfig`] NATS settings or `release.xkey_seed`.

use std::env::VarError;
use std::fmt;
use std::path::Path;

use nkeys::XKey;
use trogon_nats::{
    ClientCertificate, CredentialValue, IncompleteClientCertificate, Location, NKeySeed, NatsAuth, NatsConfig, NatsTls,
};
use trogon_service_config::SecretReference;
use trogon_std::SecretString;
use trogon_std::env::ReadEnv;
use trogon_std::fs::ReadFile;

use super::session_lease_boot_wire::{SessionLeaseBootWire, SessionLeaseNatsWire};

#[cfg(feature = "connector-authority")]
mod connections;
mod identity;
#[cfg(test)]
mod tests;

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
        let issuer_nats = resolve_nats(SessionLeaseNatsRole::Issuer, wire.issuer_nats, env)?;
        let monitor_nats = resolve_nats(SessionLeaseNatsRole::Monitor, wire.monitor_nats, env)?;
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

fn tls_debug(tls: &Result<NatsTls, trogon_nats::TlsMisconfiguration>) -> &'static str {
    match tls {
        Ok(tls) => tls.description(),
        Err(_) => "misconfigured",
    }
}

#[derive(Clone, Copy)]
enum SessionLeaseNatsRole {
    Issuer,
    Monitor,
}

/// Dedicated environment knobs for one Session lease NATS role.
struct RoleEnv {
    url: &'static str,
    creds: &'static str,
    nkey: &'static str,
    user: &'static str,
    password: &'static str,
    token: &'static str,
    jwt: &'static str,
    seed: &'static str,
    tls_cert: &'static str,
    tls_key: &'static str,
    tls_ca: &'static str,
}

impl SessionLeaseNatsRole {
    fn label(self) -> &'static str {
        match self {
            Self::Issuer => "issuer",
            Self::Monitor => "monitor",
        }
    }

    fn env(self) -> RoleEnv {
        match self {
            Self::Issuer => RoleEnv {
                url: "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_URL",
                creds: "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_CREDS",
                nkey: "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_NKEY",
                user: "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_USER",
                password: "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_PASSWORD",
                token: "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_TOKEN",
                jwt: "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_JWT",
                seed: "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_SEED",
                tls_cert: "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_TLS_CERT",
                tls_key: "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_TLS_KEY",
                tls_ca: "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_TLS_CA",
            },
            Self::Monitor => RoleEnv {
                url: "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_URL",
                creds: "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_CREDS",
                nkey: "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_NKEY",
                user: "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_USER",
                password: "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_PASSWORD",
                token: "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_TOKEN",
                jwt: "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_JWT",
                seed: "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_SEED",
                tls_cert: "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_TLS_CERT",
                tls_key: "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_TLS_KEY",
                tls_ca: "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_TLS_CA",
            },
        }
    }
}

const XKEY_SEED_ENV: &str = "TROGON_SECRETS_SESSION_LEASE_ISSUER_XKEY_SEED";

fn resolve_nats(
    role: SessionLeaseNatsRole,
    wire: SessionLeaseNatsWire,
    env: &impl ReadEnv,
) -> Result<NatsConfig, SessionLeaseBootError> {
    let keys = role.env();
    let url = layered(env, keys.url, wire.url.clone())?
        .ok_or(SessionLeaseBootError::MissingNatsUrl { role: role.label() })?;
    let servers = parse_servers(&url, role)?;
    let tls = resolve_tls(role, &wire, env)?;
    let auth = resolve_exact_auth(role, &wire, env)?;
    if matches!(auth, NatsAuth::None)
        && !matches!(
            tls,
            NatsTls::Enabled {
                client_cert: Some(_),
                ..
            }
        )
    {
        return Err(SessionLeaseBootError::Unauthenticated { role: role.label() });
    }
    Ok(NatsConfig {
        servers,
        auth,
        tls: Ok(tls),
    })
}

fn parse_servers(url: &str, role: SessionLeaseNatsRole) -> Result<Vec<String>, SessionLeaseBootError> {
    let servers: Vec<String> = url.split(',').map(str::trim).map(str::to_owned).collect();
    if servers.iter().any(String::is_empty) {
        return Err(SessionLeaseBootError::MissingNatsUrl { role: role.label() });
    }
    for server in &servers {
        if server_has_userinfo(server) || server.contains(['?', '#']) {
            return Err(SessionLeaseBootError::UrlUserinfo { role: role.label() });
        }
    }
    Ok(servers)
}

/// True when the authority carries userinfo (`user:pass@host` or `token@host`).
fn server_has_userinfo(server: &str) -> bool {
    let authority_start = server.find("://").map_or(0, |scheme_end| scheme_end + 3);
    server[authority_start..].contains('@')
}

fn resolve_exact_auth(
    role: SessionLeaseNatsRole,
    wire: &SessionLeaseNatsWire,
    env: &impl ReadEnv,
) -> Result<NatsAuth, SessionLeaseBootError> {
    let keys = role.env();
    let creds = layered(env, keys.creds, wire.creds.clone())?;
    let nkey = secret_credential(env, keys.nkey, wire.nkey.clone())?;
    let user = layered(env, keys.user, wire.user.clone())?;
    let password = secret_credential(env, keys.password, wire.password.clone())?;
    let token = secret_credential(env, keys.token, wire.token.clone())?;
    let jwt = secret_credential(env, keys.jwt, wire.jwt.clone())?;
    let seed = secret_credential(env, keys.seed, wire.seed.clone())?;

    if user.is_some() && password.is_none() {
        return Err(SessionLeaseBootError::UserWithoutPassword { role: role.label() });
    }
    if user.is_none() && password.is_some() {
        return Err(SessionLeaseBootError::PasswordWithoutUser { role: role.label() });
    }
    if jwt.is_none() && seed.is_some() {
        return Err(SessionLeaseBootError::SeedWithoutJwt { role: role.label() });
    }

    let mut selected = Vec::new();
    if let Some(raw) = creds {
        selected.push(NatsAuth::Credentials(parse_creds_location(raw, role)?));
    }
    if let Some(value) = nkey {
        selected.push(NatsAuth::NKey(parse_nkey(value, role)?));
    }
    if let (Some(user), Some(password)) = (user, password) {
        selected.push(NatsAuth::UserPassword { user, password });
    }
    if let Some(token) = token {
        selected.push(NatsAuth::Token(token));
    }
    if let Some(jwt) = jwt {
        selected.push(NatsAuth::Jwt { jwt, seed });
    }

    match (selected.pop(), selected.is_empty()) {
        (None, true) => Ok(NatsAuth::None),
        (Some(method), true) => Ok(method),
        _ => Err(SessionLeaseBootError::AmbiguousAuth { role: role.label() }),
    }
}

fn parse_creds_location(raw: String, role: SessionLeaseNatsRole) -> Result<Location, SessionLeaseBootError> {
    match Location::parse(&raw) {
        Some(Location::Path(path)) if path.is_absolute() => Ok(Location::Path(path)),
        _ => Err(SessionLeaseBootError::InvalidCredsLocation { role: role.label() }),
    }
}

fn parse_nkey(value: CredentialValue, role: SessionLeaseNatsRole) -> Result<NKeySeed, SessionLeaseBootError> {
    match value {
        CredentialValue::Env(name) => Ok(NKeySeed::Env(name)),
        CredentialValue::File(path) => Ok(NKeySeed::File(Location::Path(path))),
        CredentialValue::Literal(secret) => Ok(NKeySeed::Inline(secret)),
        CredentialValue::Unsupported(_) => Err(SessionLeaseBootError::UnsupportedSecretScheme { role: role.label() }),
    }
}

fn resolve_tls(
    role: SessionLeaseNatsRole,
    wire: &SessionLeaseNatsWire,
    env: &impl ReadEnv,
) -> Result<NatsTls, SessionLeaseBootError> {
    let keys = role.env();
    let cert = layered(env, keys.tls_cert, wire.tls_cert.clone())?;
    let key = layered(env, keys.tls_key, wire.tls_key.clone())?;
    let ca = layered(env, keys.tls_ca, wire.tls_ca.clone())?;

    let ca = match ca {
        Some(raw) => Some(parse_tls_location(raw, role)?),
        None => None,
    };
    let client_cert = match (cert, key) {
        (Some(cert), Some(key)) => Some(ClientCertificate {
            cert: parse_tls_location(cert, role)?,
            key: parse_tls_location(key, role)?,
        }),
        (Some(_), None) => {
            return Err(SessionLeaseBootError::IncompleteClientCertificate {
                role: role.label(),
                present: IncompleteClientCertificate::MissingKey.present_setting(),
                missing: IncompleteClientCertificate::MissingKey.missing_setting(),
            });
        }
        (None, Some(_)) => {
            return Err(SessionLeaseBootError::IncompleteClientCertificate {
                role: role.label(),
                present: IncompleteClientCertificate::MissingCert.present_setting(),
                missing: IncompleteClientCertificate::MissingCert.missing_setting(),
            });
        }
        (None, None) => None,
    };
    Ok(NatsTls::Enabled { ca, client_cert })
}

fn parse_tls_location(raw: String, role: SessionLeaseNatsRole) -> Result<Location, SessionLeaseBootError> {
    match Location::parse(&raw) {
        Some(Location::Path(path)) if path.is_absolute() => Ok(Location::Path(path)),
        _ => Err(SessionLeaseBootError::InvalidTlsLocation { role: role.label() }),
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

fn layered(env: &impl ReadEnv, variable: &str, file: Option<String>) -> Result<Option<String>, SessionLeaseBootError> {
    Ok(env_value(env, variable)?.or(file.filter(|value| !value.is_empty())))
}

fn env_value(env: &impl ReadEnv, variable: &str) -> Result<Option<String>, SessionLeaseBootError> {
    match env.var(variable) {
        Ok(value) if !value.is_empty() => Ok(Some(value)),
        Ok(_) | Err(VarError::NotPresent) => Ok(None),
        Err(VarError::NotUnicode(_)) => Err(SessionLeaseBootError::NotUnicode {
            variable: variable.to_owned(),
        }),
    }
}

/// Both environment overrides and boot files must name an environment or file reference.
fn secret_credential(
    env: &impl ReadEnv,
    variable: &str,
    file: Option<String>,
) -> Result<Option<CredentialValue>, SessionLeaseBootError> {
    let Some(raw) = layered(env, variable, file)? else {
        return Ok(None);
    };
    let reference: SecretReference = raw
        .parse()
        .map_err(|source| SessionLeaseBootError::SecretReference { source })?;
    Ok(Some(match reference {
        SecretReference::Env(name) => CredentialValue::Env(name.to_string()),
        SecretReference::File(path) => CredentialValue::File(path),
    }))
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
