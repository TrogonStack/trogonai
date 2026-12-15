use crate::MachineError;

const MAX_BOOT_ARGS: usize = 1023; // Darwin loader BOOT_LINE_LENGTH minus its NUL terminator.
const PDTIME: &str = "pdtime";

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
mod tests {
    use super::*;

    #[test]
    fn managed_darwin_boot_args_append_host_utc_pdtime() -> Result<(), MachineError> {
        let composed = managed_darwin_boot_args("serial=3 rd=disk0s2 -s trogon_managed_net=1", 1_797_172_822)?;
        assert_eq!(
            composed,
            "serial=3 rd=disk0s2 -s trogon_managed_net=1 pdtime=1797172822"
        );
        assert_eq!(managed_darwin_boot_args("", 1_704_067_200)?, "pdtime=1704067200");
        Ok(())
    }

    #[test]
    fn managed_darwin_boot_args_refuse_supplied_pdtime() {
        for arguments in [
            "pdtime=1797172822",
            "serial=3 pdtime=1 rd=disk0s2",
            "serial=3 pdtime=1797172822",
            "pdtime=1797172822 pdtime=1797172822",
            "pdtime",
            "pdtime=",
            "pdtime=1797172822.0",
            "pdtime=+1797172822",
            "PDTIME=1797172822",
        ] {
            assert!(
                matches!(
                    managed_darwin_boot_args(arguments, 1_797_172_822),
                    Err(MachineError::ManagedBootClock)
                ),
                "accepted counterfeit or malformed pdtime in {arguments:?}"
            );
        }
    }

    #[test]
    fn managed_darwin_boot_args_keep_unrelated_tokens() -> Result<(), MachineError> {
        let composed = managed_darwin_boot_args("pdtimefoo=1 foo=pdtime=9 serial=3", 42)?;
        assert_eq!(composed, "pdtimefoo=1 foo=pdtime=9 serial=3 pdtime=42");
        Ok(())
    }

    #[test]
    fn managed_darwin_boot_args_refuse_invalid_inputs() -> Result<(), MachineError> {
        assert!(matches!(
            managed_darwin_boot_args("serial=3\0rd=disk0s2", 42),
            Err(MachineError::ManagedBootClock)
        ));
        let too_long = "a".repeat(MAX_BOOT_ARGS);
        assert!(matches!(
            managed_darwin_boot_args(&too_long, 42),
            Err(MachineError::ManagedBootClock)
        ));
        let almost = "a".repeat(MAX_BOOT_ARGS - " pdtime=42".len());
        assert_eq!(managed_darwin_boot_args(&almost, 42)?.len(), MAX_BOOT_ARGS);
        Ok(())
    }
}
