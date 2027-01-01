use std::fmt;

/// Access to a sandbox through Daytona's own SSH gateway: where to connect and the token that opens it.
///
/// `Debug` never shows the token or the command line, which carries it.
#[derive(Clone, Eq, PartialEq)]
pub struct DaytonaSshGrant {
    pub host: String,
    pub port: u16,
    /// The SSH user name, with the sandbox ID and access token.
    pub token: String,
    /// A shell-quoted invocation of the Daytona gateway.
    pub command: String,
    /// When the token stops working, in unix seconds.
    pub expires_at: Option<u64>,
}

impl fmt::Debug for DaytonaSshGrant {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DaytonaSshGrant")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("token", &"[REDACTED]")
            .field("command", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[cfg(test)]
mod tests;
