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
//! `trogonai_missing_tool_components` follows the file-tool components the same
//! way the CLI's build script does (its docs say why): the tests that launch the
//! real `trogonai-tui` binary mark themselves
//! `#[cfg_attr(trogonai_missing_tool_components, ignore = "..")]`. A binary built
//! without the components exits at start-up, so without that each of them waits
//! out its screen timeout and reports a dead pane instead of the missing
//! prerequisite. A run that must not skip them sets
//! `TROGONAI_REQUIRE_TOOL_COMPONENTS`, and the CLI's build script, which builds
//! before this one, then fails the build instead; this script reads the same
//! directory, so it never sees a missing component under that variable.
//!
//! A test takes one `ignore` attribute, because rustc rejects a second one as
//! unused. So a test that both conditions can skip names the one flag that
//! combines them, decided here: `trogonai_ignore_terminal_tests`, or
//! `trogonai_ignore_herdr_hook_test` for the one test that also loads the Herdr
//! hook, which `mise run harness:file-tool-components` does not build.
//! `tests/launch_entry_point.rs` fails a test that declares `ignore` twice.
//!
//! `cargo:rerun-if-env-changed` is load bearing: without it a `--cfg` baked in
//! by one build could survive in a cached artifact after the variable is unset.

use std::io::{self, Write};
use std::path::PathBuf;

use constants::{HERDR_HOOK_COMPONENT, TOOL_COMPONENTS, missing_tool_components};

#[path = "build/constants.rs"]
mod constants;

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
    let skip_terminal_tests = std::env::var("TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS").is_ok_and(|value| value == "1");
    if skip_terminal_tests {
        writeln!(directives, "cargo:rustc-cfg=trogonai_skip_release_pty_tests")?;
    }
    // Read at run time, as the CLI's build script does: a build script compiled
    // in one checkout can be reused by another sharing its target directory.
    let directory = std::env::var_os("TROGONAI_HARNESS_COMPONENTS_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let manifest = std::env::var_os("CARGO_MANIFEST_DIR")?;
            Some(PathBuf::from(manifest).join("../../../target/components"))
        })
        .ok_or_else(|| io::Error::other("cargo sets CARGO_MANIFEST_DIR"))?;
    writeln!(directives, "cargo:rerun-if-env-changed=TROGONAI_HARNESS_COMPONENTS_DIR")?;
    writeln!(
        directives,
        "cargo:rustc-check-cfg=cfg(trogonai_missing_tool_components)"
    )?;
    for name in TOOL_COMPONENTS {
        let path = directory.join(name);
        // Watched even while missing, so building the components rebuilds this.
        writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
    }
    let missing_tools = !missing_tool_components(&directory).is_empty();
    if missing_tools {
        writeln!(directives, "cargo:rustc-cfg=trogonai_missing_tool_components")?;
        writeln!(
            directives,
            "cargo:warning=tool components not built, so the tests that launch trogonai-tui are skipped; build them with `mise run harness:file-tool-components`"
        )?;
    }
    let ignore_terminal_tests = skip_terminal_tests || missing_tools;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(trogonai_ignore_terminal_tests)")?;
    if ignore_terminal_tests {
        writeln!(directives, "cargo:rustc-cfg=trogonai_ignore_terminal_tests")?;
    }
    writeln!(directives, "cargo:rustc-check-cfg=cfg(trogonai_ignore_herdr_hook_test)")?;
    let herdr_hook = directory.join(HERDR_HOOK_COMPONENT);
    writeln!(directives, "cargo:rerun-if-changed={}", herdr_hook.display())?;
    if ignore_terminal_tests || !herdr_hook.is_file() {
        writeln!(directives, "cargo:rustc-cfg=trogonai_ignore_herdr_hook_test")?;
    }
    Ok(())
}
