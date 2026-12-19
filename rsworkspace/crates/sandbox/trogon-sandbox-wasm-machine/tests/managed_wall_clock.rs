use trogon_sandbox_wasm_machine::{MachineError, managed_darwin_boot_args, managed_darwin_boot_args_now};

#[test]
fn managed_host_binds_xnu_pdtime_to_the_supplied_host_utc_seconds() {
    let composed = managed_darwin_boot_args("serial=3 rd=disk0s2 -s", 1_797_172_822).expect("managed args");
    assert_eq!(composed, "serial=3 rd=disk0s2 -s pdtime=1797172822");
}

#[test]
fn managed_host_refuses_a_counterfeit_pdtime() {
    assert!(matches!(
        managed_darwin_boot_args("serial=3 rd=disk0s2 -s pdtime=1", 1_797_172_822),
        Err(MachineError::ManagedBootClock)
    ));
}

#[test]
fn managed_host_now_uses_current_host_utc_seconds() {
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("host clock")
        .as_secs();
    let composed = managed_darwin_boot_args_now("serial=3").expect("host utc");
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("host clock")
        .as_secs();
    let pdtime = composed
        .rsplit_once("pdtime=")
        .and_then(|(_, value)| value.parse::<u64>().ok())
        .expect("pdtime seconds");
    assert!(composed.starts_with("serial=3 pdtime="));
    assert!((before..=after).contains(&pdtime));
}

#[test]
fn managed_host_rejects_arguments_that_would_truncate_pdtime() {
    // The Darwin loader's CommandLine buffer holds 1023 bytes plus NUL.
    let arguments = format!("serial=3 key={}", "x".repeat(1000));
    assert!(matches!(
        managed_darwin_boot_args(&arguments, 1_797_172_822),
        Err(MachineError::ManagedBootClock)
    ));
}
