//! Mirrors `TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS` into a `--cfg` flag at build time.
//!
//! The pseudo-terminal tests mark themselves
//! `#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "..")]`, so a skip
//! lands in libtest's ignored column rather than counting as a pass. The CLI's
//! own build script explains why in full; this crate repeats the flag because
//! those tests moved here with the interactive application.
//!
//! `trogonai_embedded_herdr_hook` follows `TROGONAI_AGENT_EMBED_HERDR_HOOK` the
//! same way the CLI's does, so the release test knows whether the binary
//! carries the hook. The CLI library does the embedding.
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
    writeln!(directives, "cargo:rerun-if-env-changed=TROGONAI_AGENT_EMBED_HERDR_HOOK")?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(trogonai_embedded_herdr_hook)")?;
    if std::env::var_os("TROGONAI_AGENT_EMBED_HERDR_HOOK").is_some_and(|path| !path.is_empty()) {
        writeln!(directives, "cargo:rustc-cfg=trogonai_embedded_herdr_hook")?;
    }
    writeln!(
        directives,
        "cargo:rerun-if-env-changed=TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS"
    )?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(trogonai_skip_release_pty_tests)")?;
    if std::env::var("TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS").is_ok_and(|value| value == "1") {
        writeln!(directives, "cargo:rustc-cfg=trogonai_skip_release_pty_tests")?;
    }
    Ok(())
}
