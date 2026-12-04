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
mod tests;
