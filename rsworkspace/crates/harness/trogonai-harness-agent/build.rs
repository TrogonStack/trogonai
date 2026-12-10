//! Sets `trogonai_missing_tool_components` when the file-tool components are not built.
//!
//! The file tools have no native implementation, so the tests that run one load
//! what `mise run harness:components` builds into `target/components`.
//! `#[ignore]` cannot be decided at run time, so each of those tests is
//! `#[cfg_attr(trogonai_missing_tool_components, ignore = "..")]`: without the
//! components it lands in the runner's skipped column, never in passed.

use std::io::{self, Write};
use std::path::Path;
use std::{env, fs};

/// The artifacts `trogonai_harness_tool_roles::test_components` loads.
const ARTIFACTS: [&str; 10] = [
    "trogonai-workspace-read-tool.wasm",
    "trogonai-list-files-tool.wasm",
    "trogonai-grep-tool.wasm",
    "trogonai-glob-tool.wasm",
    "trogonai-write-tool.wasm",
    "trogonai-edit-tool.wasm",
    "trogonai-create-folder-tool.wasm",
    "trogonai-delete-tool.wasm",
    "trogonai-rename-tool.wasm",
    "trogonai-copy-tool.wasm",
];

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A build script reads the environment Cargo hands it; there is no injected environment to read through."
    )
)]
fn main() -> io::Result<()> {
    let directory = env::var_os("TROGONAI_HARNESS_COMPONENTS_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components"),
        Into::into,
    );
    // Cargo reruns this on every build while a watched path is missing, so make
    // the directory exist. Failing to, in a read-only tree, only costs that.
    #[allow(
        clippy::disallowed_methods,
        reason = "A build script runs on the build host, which has a file system even when the crate targets wasm32."
    )]
    let _ = fs::create_dir_all(&directory);

    let mut directives = io::stdout().lock();
    writeln!(directives, "cargo:rerun-if-env-changed=TROGONAI_HARNESS_COMPONENTS_DIR")?;
    writeln!(directives, "cargo:rerun-if-changed={}", directory.display())?;
    writeln!(
        directives,
        "cargo:rustc-check-cfg=cfg(trogonai_missing_tool_components)"
    )?;
    if !ARTIFACTS.iter().all(|artifact| directory.join(artifact).is_file()) {
        writeln!(directives, "cargo:rustc-cfg=trogonai_missing_tool_components")?;
        writeln!(
            directives,
            "cargo:warning=tool components not built, so the tests that run them are skipped; build them with `mise run harness:components`"
        )?;
    }
    Ok(())
}
