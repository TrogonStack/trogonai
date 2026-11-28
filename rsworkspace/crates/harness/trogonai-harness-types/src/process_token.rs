//! The identity of one running process, as opposed to its process id.
//!
//! The token is produced by the host, which reads it out of the operating
//! system, and it is stored and compared here. This module only holds the
//! grammar, so the shape a host must produce is one thing rather than one per
//! platform.

use crate::constants::{MAX_PROCESS_TOKEN_BYTES, PROCESS_BOOT_ID_HEX_LEN};
use core::fmt;
use core::str::FromStr;

/// Text that does not name a process instance.
#[derive(thiserror::Error, Debug, Clone, Copy, PartialEq, Eq)]
#[error("not a process instance token")]
pub struct InvalidProcessInstanceTokenError;

/// Whether a process id still names the run a token was captured from.
///
/// Four answers rather than three, because "cannot say" is not "not running": a host that
/// cannot identify a process has established nothing about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenMatch {
    /// The process id names the same run.
    Matched,
    /// Nothing is running under that process id.
    Missing,
    /// Something is running under it and it is not the same run.
    Mismatched,
    /// This host cannot say either way.
    Unavailable,
}

/// Which process, not merely which process id.
///
/// Two tokens are equal when they name the same run of the same process. A
/// process id that has been reused produces a different token, because the
/// start time it carries is different.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProcessInstanceToken(String);

impl ProcessInstanceToken {
    /// The token text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProcessInstanceToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for ProcessInstanceToken {
    type Err = InvalidProcessInstanceTokenError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() || text.len() > MAX_PROCESS_TOKEN_BYTES {
            return Err(InvalidProcessInstanceTokenError);
        }
        if !text.bytes().all(|byte| {
            byte.is_ascii() && !byte.is_ascii_uppercase() && !byte.is_ascii_whitespace() && !byte.is_ascii_control()
        }) {
            return Err(InvalidProcessInstanceTokenError);
        }

        let mut parts = text.split(':');
        let platform = parts.next().ok_or(InvalidProcessInstanceTokenError)?;
        let boot_id = parts.next().ok_or(InvalidProcessInstanceTokenError)?;
        if !is_lower_hex(boot_id, PROCESS_BOOT_ID_HEX_LEN) {
            return Err(InvalidProcessInstanceTokenError);
        }

        match platform {
            "linux" => {
                let start_ticks = parts.next().ok_or(InvalidProcessInstanceTokenError)?;
                if parts.next().is_some() || !is_canonical_decimal(start_ticks) {
                    return Err(InvalidProcessInstanceTokenError);
                }
            }
            "macos" => {
                let start_sec = parts.next().ok_or(InvalidProcessInstanceTokenError)?;
                let start_usec = parts.next().ok_or(InvalidProcessInstanceTokenError)?;
                if parts.next().is_some() || !is_canonical_decimal(start_sec) || !is_canonical_decimal(start_usec) {
                    return Err(InvalidProcessInstanceTokenError);
                }
            }
            _ => return Err(InvalidProcessInstanceTokenError),
        }

        Ok(Self(text.to_owned()))
    }
}

fn is_lower_hex(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_canonical_decimal(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    if value.len() > 1 && value.starts_with('0') {
        return false;
    }
    value.bytes().all(|byte| byte.is_ascii_digit()) && value.parse::<u64>().is_ok()
}

#[cfg(test)]
mod tests;
