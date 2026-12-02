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
mod tests {
    use super::*;

    #[test]
    fn decodes_the_runner_shape() {
        let body = br#"{"exit":"ok","stdout":"aGkK","stderr":"","stdout_truncated":false,"stderr_truncated":true}"#;
        let outcome = RunOutcome::from_json(body).expect("decodes");
        assert_eq!(outcome.exit, RunExit::Ok);
        assert_eq!(outcome.stdout, b"hi\n");
        assert!(outcome.stderr.is_empty());
        assert!(!outcome.stdout_truncated && outcome.stderr_truncated);
    }

    #[test]
    fn decodes_an_err_exit() {
        let body = br#"{"exit":"err","stdout":"","stderr":"","stdout_truncated":false,"stderr_truncated":false}"#;
        assert_eq!(RunOutcome::from_json(body).expect("decodes").exit, RunExit::Err);
    }

    #[test]
    fn bad_base64_and_bad_json_are_typed() {
        let bad = br#"{"exit":"ok","stdout":"!!","stderr":"","stdout_truncated":false,"stderr_truncated":false}"#;
        assert!(matches!(RunOutcome::from_json(bad), Err(InvokeError::Base64(_))));
        assert!(matches!(RunOutcome::from_json(b"nope"), Err(InvokeError::Decode(_))));
    }
}
