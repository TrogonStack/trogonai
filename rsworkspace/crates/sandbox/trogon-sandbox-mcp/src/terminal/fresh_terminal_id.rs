use trogon_sandbox_contract::{TerminalId, TerminalIdError};

use crate::fresh_hex::fresh_hex;

/// A terminal id for a client that did not pick one.
pub(crate) fn fresh_terminal_id() -> Result<TerminalId, TerminalIdError> {
    TerminalId::new(format!("mcp-{}", fresh_hex()))
}

#[cfg(test)]
mod tests;
