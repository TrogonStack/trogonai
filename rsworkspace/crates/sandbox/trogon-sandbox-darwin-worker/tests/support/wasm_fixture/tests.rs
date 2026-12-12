#[test]
fn first_party_native_does_not_require_a_wasm_module() -> anyhow::Result<()> {
    super::verify_module(&serde_json::json!({}), true, None)?;
    assert_eq!(super::mode(&serde_json::json!({})), "native");
    Ok(())
}

#[test]
fn first_party_wasm_requires_the_exact_pinned_core() -> anyhow::Result<()> {
    let core = tempfile::NamedTempFile::new()?;
    std::fs::write(core.path(), b"synthetic core")?;
    let pinned = serde_json::json!({"module":{"digest":trogon_sandbox_darwin_runtime::digest_boot_file(core.path())?}});
    assert_eq!(super::mode(&pinned), "wasm");
    assert!(super::verify_module(&pinned, true, None).is_err());
    super::verify_module(&pinned, true, Some(core.path().as_os_str()))?;
    std::fs::write(core.path(), b"different synthetic core")?;
    assert!(super::verify_module(&pinned, true, Some(core.path().as_os_str())).is_err());
    super::verify_module(&pinned, false, None)?;
    Ok(())
}
