//! Sets `trogonai_missing_tool_components` when the file-tool components are not built.
//!
//! The file tools have no native implementation, so the tests that run one load
//! what `mise run harness:components` builds into `target/components`.
//! `#[ignore]` cannot be decided at run time, so each of those tests is
//! `#[cfg_attr(trogonai_missing_tool_components, ignore = "..")]`: without the
//! components it lands in the runner's skipped column, never in passed.
//!
//! A run that must not skip them (the pull request job that runs this crate's
//! tests) sets `TROGONAI_REQUIRE_TOOL_COMPONENTS`, and then a missing component
//! fails this build script instead of setting the cfg.

use std::io::{self, Write};
use std::path::Path;
use std::{env, fs};

use constants::ARTIFACTS;

#[path = "build/constants.rs"]
mod constants;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A build script reads the environment Cargo hands it; there is no injected environment to read through."
    )
)]
#[allow(
    clippy::disallowed_methods,
    reason = "A build script runs on the host, which has a file system even when the crate targets wasm32."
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
    writeln!(
        directives,
        "cargo:rerun-if-env-changed=TROGONAI_REQUIRE_TOOL_COMPONENTS"
    )?;
    writeln!(directives, "cargo:rerun-if-changed={}", directory.display())?;
    writeln!(
        directives,
        "cargo:rustc-check-cfg=cfg(trogonai_missing_tool_components)"
    )?;
    let missing: Vec<&str> = ARTIFACTS
        .iter()
        .copied()
        .filter(|artifact| !directory.join(artifact).is_file())
        .collect();
    if !missing.is_empty() {
        if env::var_os("TROGONAI_REQUIRE_TOOL_COMPONENTS").is_some() {
            return Err(io::Error::other(format!(
                "TROGONAI_REQUIRE_TOOL_COMPONENTS is set but {} is missing {}; build them with `mise run harness:file-tool-components`",
                directory.display(),
                missing.join(", ")
            )));
        }
        writeln!(directives, "cargo:rustc-cfg=trogonai_missing_tool_components")?;
        writeln!(
            directives,
            "cargo:warning=tool components not built, so the tests that run them are skipped; build them with `mise run harness:components`"
        )?;
    }
    Ok(())
}
