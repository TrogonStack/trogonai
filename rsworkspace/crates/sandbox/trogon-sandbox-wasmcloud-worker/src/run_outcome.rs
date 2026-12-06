use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;

use crate::InvokeError;

/// How the guest's `run` returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunExit {
    /// `run` returned `ok`.
    Ok,
    /// `run` returned `err`.
    Err,
}

/// What the runner captured from one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    pub exit: RunExit,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// The runner capped stdout, so `stdout` is a prefix.
    pub stdout_truncated: bool,
    /// The runner capped stderr, so `stderr` is a prefix.
    pub stderr_truncated: bool,
}

#[derive(Deserialize)]
struct Wire {
    exit: RunExit,
    stdout: String,
    stderr: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
}

impl RunOutcome {
    /// Decodes the runner's `200` body.
    pub fn from_json(body: &[u8]) -> Result<Self, InvokeError> {
        let wire: Wire = serde_json::from_slice(body).map_err(InvokeError::Decode)?;
        Ok(Self {
            exit: wire.exit,
            stdout: STANDARD.decode(wire.stdout).map_err(InvokeError::Base64)?,
            stderr: STANDARD.decode(wire.stderr).map_err(InvokeError::Base64)?,
            stdout_truncated: wire.stdout_truncated,
            stderr_truncated: wire.stderr_truncated,
        })
    }
}

#[cfg(test)]
mod tests;
