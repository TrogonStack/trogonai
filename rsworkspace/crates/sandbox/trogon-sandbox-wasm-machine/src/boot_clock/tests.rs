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
