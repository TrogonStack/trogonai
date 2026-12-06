use std::io;
use std::process::Command;

#[test]
fn doctor_preserves_the_preflight_schema_and_unsupported_capabilities() -> io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-darwin-vm-host"))
        .arg("--doctor")
        .output()?;
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(io::Error::other)?;
    let mut keys = report
        .as_object()
        .ok_or_else(|| io::Error::other("doctor report must be an object"))?
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "available",
            "backend",
            "cold_disk_snapshot",
            "git_relay",
            "guest_arch",
            "live_mount",
            "memory_restore",
            "metal",
            "model_relay"
        ]
    );
    assert_eq!(report["guest_arch"], "arm64");
    assert_eq!(report["memory_restore"], false);
    let available = report["available"]
        .as_bool()
        .ok_or_else(|| io::Error::other("doctor availability must be boolean"))?;
    assert_eq!(report["cold_disk_snapshot"], available);
    assert_eq!(report["live_mount"], available);
    assert_eq!(report["model_relay"], available);
    assert_eq!(report["git_relay"], available);
    if !available {
        assert_eq!(report["metal"], false);
    }
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        assert_eq!(report["backend"], "apple_virtualization");
    } else {
        assert_eq!(report["backend"], "unsupported");
        assert!(!available);
    }
    Ok(())
}
