mod constants;

pub use self::constants::{BOARD_NATS_CA, BOARD_NATS_CERT, BOARD_NATS_CREDS, BOARD_NATS_KEY, BOARD_NATS_URL};
use trogon_nats::{ClientCertificate, Location, NatsAuth, NatsConfig, NatsTls};
use trogon_std::env::{ReadEnv, non_blank_var};

/// How the gateway proves its identity to NATS. A process holds exactly one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardNatsIdentity {
    Credentials(Location),
    ClientCertificate(ClientCertificate),
}

/// The gateway's NATS connection settings. TLS is always required; `ca`
/// adds to the system roots for verifying the server in either identity mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardNatsConnection {
    servers: Vec<String>,
    identity: BoardNatsIdentity,
    ca: Option<Location>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BoardNatsSettingsError {
    #[error("missing {BOARD_NATS_URL}")]
    MissingUrl,
    #[error(
        "set {BOARD_NATS_CREDS} for a credentials file, or {BOARD_NATS_CERT} and {BOARD_NATS_KEY} for a client certificate"
    )]
    MissingIdentity,
    #[error(
        "{BOARD_NATS_CREDS} and a client certificate in {BOARD_NATS_CERT} and {BOARD_NATS_KEY} are mutually exclusive"
    )]
    ConflictingIdentities,
    #[error("{present} requires {missing}")]
    IncompleteClientCertificate {
        present: &'static str,
        missing: &'static str,
    },
    #[error("{setting} must be a file path")]
    UnsupportedLocation { setting: &'static str },
}

impl BoardNatsConnection {
    pub fn from_env(env: &impl ReadEnv) -> Result<Self, BoardNatsSettingsError> {
        let servers: Vec<String> = non_blank_var(env, BOARD_NATS_URL)
            .map(|url| {
                url.split(',')
                    .map(str::trim)
                    .filter(|server| !server.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if servers.is_empty() {
            return Err(BoardNatsSettingsError::MissingUrl);
        }
        let credentials = file_location(env, BOARD_NATS_CREDS)?;
        let cert = file_location(env, BOARD_NATS_CERT)?;
        let key = file_location(env, BOARD_NATS_KEY)?;
        let identity = match (credentials, cert, key) {
            (Some(_), Some(_), _) | (Some(_), _, Some(_)) => {
                return Err(BoardNatsSettingsError::ConflictingIdentities);
            }
            (Some(credentials), None, None) => BoardNatsIdentity::Credentials(credentials),
            (None, Some(cert), Some(key)) => BoardNatsIdentity::ClientCertificate(ClientCertificate { cert, key }),
            (None, Some(_), None) => {
                return Err(BoardNatsSettingsError::IncompleteClientCertificate {
                    present: BOARD_NATS_CERT,
                    missing: BOARD_NATS_KEY,
                });
            }
            (None, None, Some(_)) => {
                return Err(BoardNatsSettingsError::IncompleteClientCertificate {
                    present: BOARD_NATS_KEY,
                    missing: BOARD_NATS_CERT,
                });
            }
            (None, None, None) => return Err(BoardNatsSettingsError::MissingIdentity),
        };
        Ok(Self {
            servers,
            identity,
            ca: file_location(env, BOARD_NATS_CA)?,
        })
    }

    pub fn servers(&self) -> &[String] {
        &self.servers
    }

    pub fn identity(&self) -> &BoardNatsIdentity {
        &self.identity
    }

    pub fn nats_config(&self) -> NatsConfig {
        let ca = self.ca.clone();
        let (auth, client_cert) = match &self.identity {
            BoardNatsIdentity::Credentials(credentials) => (NatsAuth::Credentials(credentials.clone()), None),
            BoardNatsIdentity::ClientCertificate(certificate) => (NatsAuth::None, Some(certificate.clone())),
        };
        NatsConfig::new(self.servers.clone(), auth).with_tls(NatsTls::Enabled { ca, client_cert })
    }
}

fn file_location(env: &impl ReadEnv, setting: &'static str) -> Result<Option<Location>, BoardNatsSettingsError> {
    match non_blank_var(env, setting).as_deref().and_then(Location::parse) {
        Some(Location::Unsupported(_)) => Err(BoardNatsSettingsError::UnsupportedLocation { setting }),
        location => Ok(location),
    }
}

#[cfg(test)]
mod tests;
