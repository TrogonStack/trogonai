use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::ffi::OsStr;
use std::path::Path;

pub fn verify_module(manifest: &Value, first_party: bool, core: Option<&OsStr>) -> Result<()> {
    if !first_party || manifest["module"].is_null() {
        return Ok(());
    }
    let core = core.context("first-party Wasm conformance requires SANDBOX_ARM64_CORE")?;
    let expected: trogon_sandbox_contract::Digest = serde_json::from_value(manifest["module"]["digest"].clone())
        .context("first-party Wasm conformance requires a managed module pin")?;
    ensure!(
        trogon_sandbox_darwin_runtime::digest_boot_file(Path::new(core))? == expected,
        "worker manifest pins a different core module from SANDBOX_ARM64_CORE"
    );
    Ok(())
}

pub fn mode(manifest: &Value) -> &'static str {
    if manifest["module"].is_null() { "native" } else { "wasm" }
}

#[cfg(test)]
mod tests {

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
        let pinned =
            serde_json::json!({"module":{"digest":trogon_sandbox_darwin_runtime::digest_boot_file(core.path())?}});
        assert_eq!(super::mode(&pinned), "wasm");
        assert!(super::verify_module(&pinned, true, None).is_err());
        super::verify_module(&pinned, true, Some(core.path().as_os_str()))?;
        std::fs::write(core.path(), b"different synthetic core")?;
        assert!(super::verify_module(&pinned, true, Some(core.path().as_os_str())).is_err());
        super::verify_module(&pinned, false, None)?;
        Ok(())
    }
}
