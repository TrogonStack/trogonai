mod constants;

pub use self::constants::{BOARD_NATS_CA, BOARD_NATS_CERT, BOARD_NATS_CREDS, BOARD_NATS_KEY, BOARD_NATS_URL};
use trogon_nats::{ClientCertificate, Location, NatsConfig};
use trogon_std::env::ReadEnv;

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
    #[error("set {BOARD_NATS_CREDS} for a credentials file, or {BOARD_NATS_CERT} and {BOARD_NATS_KEY} for a client certificate")]
    MissingIdentity,
    #[error("{BOARD_NATS_CREDS} and a client certificate in {BOARD_NATS_CERT} and {BOARD_NATS_KEY} are mutually exclusive")]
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
    pub fn from_env(_env: &impl ReadEnv) -> Result<Self, BoardNatsSettingsError> {
        Err(BoardNatsSettingsError::MissingIdentity)
    }

    pub fn servers(&self) -> &[String] {
        &self.servers
    }

    pub fn identity(&self) -> &BoardNatsIdentity {
        &self.identity
    }

    pub fn nats_config(&self) -> NatsConfig {
        NatsConfig::new(self.servers.clone(), trogon_nats::NatsAuth::None)
    }
}

#[cfg(test)]
mod tests;
