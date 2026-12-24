use super::ConsoleError;
use crate::cli::ConsoleAuthMode;

/// The selected authentication mode with the one setting it needs.
pub(crate) enum ConsoleSignIn<'a> {
    DirectOidc { client_id: &'a str },
    TrustedProxy { audience: &'a str },
    JwtOnly { audience: &'a str },
}

impl<'a> ConsoleSignIn<'a> {
    pub(crate) fn try_new(
        mode: ConsoleAuthMode,
        client_id: Option<&'a str>,
        proxy_audience: Option<&'a str>,
    ) -> Result<Self, ConsoleError> {
        match (mode, client_id, proxy_audience) {
            (ConsoleAuthMode::DirectOidc, Some(client_id), None) => Ok(Self::DirectOidc { client_id }),
            (ConsoleAuthMode::TrustedProxy, None, Some(audience)) => Ok(Self::TrustedProxy { audience }),
            (ConsoleAuthMode::JwtOnly, None, Some(audience)) => Ok(Self::JwtOnly { audience }),
            _ => Err(ConsoleError::Configuration),
        }
    }
}
