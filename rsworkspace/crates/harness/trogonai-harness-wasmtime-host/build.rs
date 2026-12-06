//! Mirrors `TROGONAI_AGENT_SKIP_COMPONENT_TESTS` into a `--cfg` flag at build time.
//!
//! `tests/support/mod.rs`'s `required_component()` already fails loudly by
//! default when a `.wasm` artifact is missing. Its opt-out is a runtime-only
//! check: a test that sees the variable set prints why and returns early
//! without panicking, which libtest counts as **passed**, indistinguishable
//! in a `test result:` summary line from that same test having genuinely run
//! against a real component. A floor of N passed tests was satisfiable by N
//! skips just as well as by N real runs.
//!
//! `#[ignore]` cannot be made conditional on a runtime env var in stable
//! Rust's built-in test harness, so this crate mirrors the variable into
//! `trogonai_skip_component_tests` here instead: each test that calls
//! `required_component()` is marked `#[cfg_attr(trogonai_skip_component_tests,
//! ignore = "..")]`, so a skip lands in libtest's own ignored column, honest
//! in every runner including a bare `cargo test` nobody wrapped.
//!
//! `cargo:rerun-if-env-changed=TROGONAI_AGENT_SKIP_COMPONENT_TESTS` below is load
//! bearing, not boilerplate: without it, cargo has no reason to think this
//! script's output depends on that variable, so a `--cfg` baked in by one
//! build can survive untouched in a cached artifact after the variable is
//! unset, tests going on being silently ignored with nothing in the
//! environment left to explain why.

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
