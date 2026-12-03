#[test]
fn requires_explicit_managed_guest_network_configuration() -> std::io::Result<()> {
    for arguments in [
        vec![],
        vec!["--managed-wasm-guest"],
        vec!["--managed-wasm-guest", "--interface", "en1"],
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-darwin-init"))
            .args(arguments)
            .output()?;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        #[cfg(target_os = "macos")]
        assert!(String::from_utf8_lossy(&output.stderr).contains("requires --managed-wasm-guest --interface en0"));
    }
    Ok(())
}
