//! TLS and authentication parsing shared by Session and journal lease roles.
//! Every role reads only its own environment prefix and dedicated boot table.
use crate::session_lease_boot_wire::SessionLeaseNatsWire;
use std::env::VarError;
use trogon_nats::{
    ClientCertificate, CredentialValue, IncompleteClientCertificate, Location, NKeySeed, NatsAuth, NatsConfig, NatsTls,
};
use trogon_service_config::SecretReference;
use trogon_std::env::ReadEnv;

pub(crate) fn tls_debug(tls: &Result<NatsTls, trogon_nats::TlsMisconfiguration>) -> &'static str {
    match tls {
        Ok(tls) => tls.description(),
        Err(_) => "misconfigured",
    }
}

#[derive(Clone, Copy)]
pub(crate) enum LeaseNatsRole {
    Issuer,
    Monitor,
    PrimaryIssuer,
    PrimaryMonitor,
    PrimaryHistory,
    RecoveryIssuer,
    RecoveryMonitor,
    RecoveryHistory,
}
impl LeaseNatsRole {
    fn label(self) -> &'static str {
        match self {
            Self::Issuer => "issuer",
            Self::Monitor => "monitor",
            Self::PrimaryIssuer => "primary issuer",
            Self::PrimaryMonitor => "primary monitor",
            Self::PrimaryHistory => "primary history",
            Self::RecoveryIssuer => "recovery issuer",
            Self::RecoveryMonitor => "recovery monitor",
            Self::RecoveryHistory => "recovery history",
        }
    }

    fn variable(self, field: &str) -> String {
        let prefix = match self {
            Self::Issuer => "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS",
            Self::Monitor => "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS",
            Self::PrimaryIssuer => "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_ISSUER_NATS",
            Self::PrimaryMonitor => "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_MONITOR_NATS",
            Self::PrimaryHistory => "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_HISTORY_NATS",
            Self::RecoveryIssuer => "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_ISSUER_NATS",
            Self::RecoveryMonitor => "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_MONITOR_NATS",
            Self::RecoveryHistory => "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_HISTORY_NATS",
        };
        format!("{prefix}_{field}")
    }
}

pub(crate) fn resolve_nats(
    role: LeaseNatsRole,
    wire: SessionLeaseNatsWire,
    env: &impl ReadEnv,
) -> Result<NatsConfig, LeaseNatsError> {
    let url = layered(env, &role.variable("URL"), wire.url.clone())?
        .ok_or(LeaseNatsError::MissingNatsUrl { role: role.label() })?;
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
        return Err(LeaseNatsError::Unauthenticated { role: role.label() });
    }
    Ok(NatsConfig {
        servers,
        auth,
        tls: Ok(tls),
    })
}

fn parse_servers(url: &str, role: LeaseNatsRole) -> Result<Vec<String>, LeaseNatsError> {
    let servers: Vec<String> = url.split(',').map(str::trim).map(str::to_owned).collect();
    if servers.iter().any(String::is_empty) {
        return Err(LeaseNatsError::MissingNatsUrl { role: role.label() });
    }
    for server in &servers {
        if server_has_userinfo(server) || server.contains(['?', '#']) {
            return Err(LeaseNatsError::UrlUserinfo { role: role.label() });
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
    role: LeaseNatsRole,
    wire: &SessionLeaseNatsWire,
    env: &impl ReadEnv,
) -> Result<NatsAuth, LeaseNatsError> {
    let creds = layered(env, &role.variable("CREDS"), wire.creds.clone())?;
    let nkey = secret_credential(env, &role.variable("NKEY"), wire.nkey.clone())?;
    let user = layered(env, &role.variable("USER"), wire.user.clone())?;
    let password = secret_credential(env, &role.variable("PASSWORD"), wire.password.clone())?;
    let token = secret_credential(env, &role.variable("TOKEN"), wire.token.clone())?;
    let jwt = secret_credential(env, &role.variable("JWT"), wire.jwt.clone())?;
    let seed = secret_credential(env, &role.variable("SEED"), wire.seed.clone())?;

    if user.is_some() && password.is_none() {
        return Err(LeaseNatsError::UserWithoutPassword { role: role.label() });
    }
    if user.is_none() && password.is_some() {
        return Err(LeaseNatsError::PasswordWithoutUser { role: role.label() });
    }
    if jwt.is_none() && seed.is_some() {
        return Err(LeaseNatsError::SeedWithoutJwt { role: role.label() });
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
        _ => Err(LeaseNatsError::AmbiguousAuth { role: role.label() }),
    }
}

fn parse_creds_location(raw: String, role: LeaseNatsRole) -> Result<Location, LeaseNatsError> {
    match Location::parse(&raw) {
        Some(Location::Path(path)) if path.is_absolute() => Ok(Location::Path(path)),
        _ => Err(LeaseNatsError::InvalidCredsLocation { role: role.label() }),
    }
}

fn parse_nkey(value: CredentialValue, role: LeaseNatsRole) -> Result<NKeySeed, LeaseNatsError> {
    match value {
        CredentialValue::Env(name) => Ok(NKeySeed::Env(name)),
        CredentialValue::File(path) => Ok(NKeySeed::File(Location::Path(path))),
        CredentialValue::Literal(secret) => Ok(NKeySeed::Inline(secret)),
        CredentialValue::Unsupported(_) => Err(LeaseNatsError::UnsupportedSecretScheme { role: role.label() }),
    }
}

fn resolve_tls(
    role: LeaseNatsRole,
    wire: &SessionLeaseNatsWire,
    env: &impl ReadEnv,
) -> Result<NatsTls, LeaseNatsError> {
    let cert = layered(env, &role.variable("TLS_CERT"), wire.tls_cert.clone())?;
    let key = layered(env, &role.variable("TLS_KEY"), wire.tls_key.clone())?;
    let ca = layered(env, &role.variable("TLS_CA"), wire.tls_ca.clone())?;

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
            return Err(LeaseNatsError::IncompleteClientCertificate {
                role: role.label(),
                present: IncompleteClientCertificate::MissingKey.present_setting(),
                missing: IncompleteClientCertificate::MissingKey.missing_setting(),
            });
        }
        (None, Some(_)) => {
            return Err(LeaseNatsError::IncompleteClientCertificate {
                role: role.label(),
                present: IncompleteClientCertificate::MissingCert.present_setting(),
                missing: IncompleteClientCertificate::MissingCert.missing_setting(),
            });
        }
        (None, None) => None,
    };
    Ok(NatsTls::Enabled { ca, client_cert })
}

fn parse_tls_location(raw: String, role: LeaseNatsRole) -> Result<Location, LeaseNatsError> {
    match Location::parse(&raw) {
        Some(Location::Path(path)) if path.is_absolute() => Ok(Location::Path(path)),
        _ => Err(LeaseNatsError::InvalidTlsLocation { role: role.label() }),
    }
}

pub(crate) fn layered(
    env: &impl ReadEnv,
    variable: &str,
    file: Option<String>,
) -> Result<Option<String>, LeaseNatsError> {
    Ok(env_value(env, variable)?.or(file.filter(|value| !value.is_empty())))
}

fn env_value(env: &impl ReadEnv, variable: &str) -> Result<Option<String>, LeaseNatsError> {
    match env.var(variable) {
        Ok(value) if !value.is_empty() => Ok(Some(value)),
        Ok(_) | Err(VarError::NotPresent) => Ok(None),
        Err(VarError::NotUnicode(_)) => Err(LeaseNatsError::NotUnicode {
            variable: variable.to_owned(),
        }),
    }
}

/// Both environment overrides and boot files must name an environment or file reference.
fn secret_credential(
    env: &impl ReadEnv,
    variable: &str,
    file: Option<String>,
) -> Result<Option<CredentialValue>, LeaseNatsError> {
    let Some(raw) = layered(env, variable, file)? else {
        return Ok(None);
    };
    let reference: SecretReference = raw
        .parse()
        .map_err(|source| LeaseNatsError::SecretReference { source })?;
    Ok(Some(match reference {
        SecretReference::Env(name) => CredentialValue::Env(name.to_string()),
        SecretReference::File(path) => CredentialValue::File(path),
    }))
}

#[derive(Debug, thiserror::Error)]
pub enum LeaseNatsError {
    #[error("{role} NATS url is required and must not default to release settings")]
    MissingNatsUrl { role: &'static str },
    #[error("{role} NATS url must not carry userinfo")]
    UrlUserinfo { role: &'static str },
    #[error("{role} NATS identity must be explicitly authenticated")]
    Unauthenticated { role: &'static str },
    #[error("{role} NATS authentication is ambiguous; set exactly one method")]
    AmbiguousAuth { role: &'static str },
    #[error("{role} NATS user requires a password; user-only token fallback is refused")]
    UserWithoutPassword { role: &'static str },
    #[error("{role} NATS password requires a user")]
    PasswordWithoutUser { role: &'static str },
    #[error("{role} NATS seed requires a jwt")]
    SeedWithoutJwt { role: &'static str },
    #[error("{role} NATS credentials location is invalid")]
    InvalidCredsLocation { role: &'static str },
    #[error("{role} NATS TLS material location is invalid")]
    InvalidTlsLocation { role: &'static str },
    #[error("{role} NATS secret scheme is not supported")]
    UnsupportedSecretScheme { role: &'static str },
    #[error("{role} NATS client certificate is incomplete: {present} is set without {missing}")]
    IncompleteClientCertificate {
        role: &'static str,
        present: &'static str,
        missing: &'static str,
    },
    #[error("NATS secrets must be env://NAME or file:///path")]
    SecretReference {
        #[source]
        source: trogon_service_config::SecretReferenceError,
    },
    #[error("boot environment variable {variable} is not valid UTF-8")]
    NotUnicode { variable: String },
}
