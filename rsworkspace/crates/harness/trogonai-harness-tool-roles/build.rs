//! Mirrors `TROGONAI_AGENT_SKIP_COMPONENT_TESTS` into a `--cfg` flag at build time.
//!
//! The unit tests that run a built component mark themselves
//! `#[cfg_attr(trogonai_skip_component_tests, ignore = "..")]`, so a skip
//! lands in libtest's ignored column rather than counting as a pass.
//! `trogonai-harness-wasmtime-host`'s build script explains why in full; this
//! crate repeats the flag because a `--cfg` reaches only the crate whose build
//! script sets it.
//!
//! `cargo:rerun-if-env-changed` is load bearing: without it a `--cfg` baked in
//! by one build could survive in a cached artifact after the variable is unset.

use std::io::{self, Write};

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A build script reads the environment Cargo hands it; there is no injected environment to read through."
    )
)]
fn main() -> io::Result<()> {
    let mut directives = io::stdout().lock();
    writeln!(
        directives,
        "cargo:rerun-if-env-changed=TROGONAI_AGENT_SKIP_COMPONENT_TESTS"
    )?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(trogonai_skip_component_tests)")?;
    if std::env::var("TROGONAI_AGENT_SKIP_COMPONENT_TESTS").is_ok_and(|value| value == "1") {
        writeln!(directives, "cargo:rustc-cfg=trogonai_skip_component_tests")?;
    }
    Ok(())
}
