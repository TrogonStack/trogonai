use crate::MachineError;

mod constants;
use constants::{MAX_BOOT_ARGS, PDTIME};

/// Compose the XNU boot-time contract for a managed Darwin guest.
///
/// Host UTC seconds become `pdtime`. A caller-supplied `pdtime` is refused so
/// an authenticated managed guest cannot take a counterfeit clock.
pub fn managed_darwin_boot_args(arguments: &str, host_unix_seconds: u64) -> Result<String, MachineError> {
    if !(1..=i64::MAX as u64).contains(&host_unix_seconds)
        || arguments.as_bytes().contains(&0)
        || arguments.len() > MAX_BOOT_ARGS
    {
        return Err(MachineError::ManagedBootClock);
    }
    if arguments.split_whitespace().any(is_pdtime_token) {
        return Err(MachineError::ManagedBootClock);
    }
    let mut composed = arguments.to_owned();
    if !composed.is_empty() {
        composed.push(' ');
    }
    composed.push_str(&format!("{PDTIME}={host_unix_seconds}"));
    if composed.len() > MAX_BOOT_ARGS {
        return Err(MachineError::ManagedBootClock);
    }
    Ok(composed)
}

pub fn managed_darwin_boot_args_now(arguments: &str) -> Result<String, MachineError> {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    managed_darwin_boot_args(arguments, seconds)
}

fn is_pdtime_token(token: &str) -> bool {
    let key = token.split_once('=').map_or(token, |(key, _)| key);
    key.eq_ignore_ascii_case(PDTIME)
}

#[cfg(test)]
mod tests;
