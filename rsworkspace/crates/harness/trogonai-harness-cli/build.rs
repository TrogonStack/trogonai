//! Mirrors `TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS` into a `--cfg` flag at build time.
//!
//! `tests/release_binary_pty.rs`'s own skip path used to be a runtime-only
//! check: a test that saw the variable set returned early without panicking,
//! which libtest counts as **passed**, indistinguishable in a `test result:`
//! summary line from that same test having genuinely driven a real pty. A
//! floor of 5 passed tests was satisfiable by 5 skips just as well as by 5
//! real runs.
//!
//! `#[ignore]` cannot be made conditional on a runtime env var in stable
//! Rust's built-in test harness, so this crate mirrors the variable into
//! `trogonai_skip_release_pty_tests` here instead: `tests/release_binary_pty.rs`
//! marks each of its five tests `#[cfg_attr(trogonai_skip_release_pty_tests,
//! ignore = "..")]`, so a skip lands in libtest's own ignored column, honest
//! in every runner including a bare `cargo test` nobody wrapped.
//!
//! `cargo:rerun-if-env-changed=TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS` below is load
//! bearing, not boilerplate: without it, cargo has no reason to think
//! this script's output depends on that variable, so a `--cfg` baked in by
//! one build can survive untouched in a cached artifact after the variable
//! is unset, unset tests going on being silently ignored with nothing in
//! the environment left to explain why.
//!
//! `TROGONAI_AGENT_EMBED_HERDR_HOOK` names a built `trogonai-herdr-hook.wasm` to
//! carry inside the binary, so a release reports to Herdr with nothing to
//! install beside it. It is a build variable rather than a cargo feature so
//! that `--all-features` builds, which never built the component, still
//! compile. A path that is set but not a file fails the build: a release that
//! silently left the component out would look finished and not be.
//!
//! The binary carries every file-tool component (`src/constants.rs`
//! lists them) and serves its file tools from them, with nothing installed
//! beside it. They come from the directory `TROGONAI_AGENT_EMBED_TOOL_COMPONENTS`
//! names, which must hold all of them (a release sets it, and a release missing
//! one fails to build), or else from the workspace's `target/components`, where
//! `mise run harness:components` builds them. A build that finds none there still
//! compiles, and has no file tools: it says so when a session asks for them.
//!
//! A release also carries their code precompiled for its target, from the
//! directory `TROGONAI_AGENT_EMBED_PRECOMPILED_TOOL_COMPONENTS` names (one
//! `<name>.cwasm` per component, which `trogonai-precompile-components` writes),
//! so it loads them without compiling. Code a host cannot run, such as code
//! compiled for CPU features it lacks, is compiled from the component instead.

#![expect(
    clippy::expect_used,
    reason = "a build script stops the build by panicking with the step that failed"
)]

use std::io::{self, Write};

#[path = "src/constants.rs"]
mod constants;

use constants::{
    CHECK_TOOL_COMPONENT, EMBED_APPROVER_VARIABLE, EMBED_CHECKER_VARIABLE, EMBED_PRECOMPILED_TOOLS_VARIABLE,
    EMBED_TOOLS_VARIABLE, EMBED_VARIABLE, OTLP_EXPORTER_VARIABLE, TOOL_COMPONENTS,
};

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A build script reads the environment Cargo hands it; there is no injected environment to read through."
    )
)]
fn main() -> io::Result<()> {
    let mut directives = io::stdout().lock();
    writeln!(directives, "cargo:rerun-if-env-changed={EMBED_TOOLS_VARIABLE}")?;
    writeln!(
        directives,
        "cargo:rustc-check-cfg=cfg(trogonai_embedded_tool_components)"
    )?;
    let named = std::env::var_os(EMBED_TOOLS_VARIABLE).filter(|path| !path.is_empty());
    let required = named.is_some();
    let directory = named.map_or_else(
        // Read at run time: a build script compiled in one checkout can be
        // reused by another sharing its target directory, and `env!` would
        // keep pointing at the first.
        || {
            std::path::Path::new(&std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"))
                .join("../../../target/components")
        },
        std::path::PathBuf::from,
    );
    let directory = std::path::absolute(&directory).expect("the components path resolves");
    let mut all_there = true;
    for name in TOOL_COMPONENTS {
        let path = directory.join(name);
        // Watched even while missing, so building the components rebuilds
        // this binary with them.
        writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
        if !path.is_file() {
            assert!(
                !required,
                "{EMBED_TOOLS_VARIABLE} names {} but it has no {name}; run mise run harness:components",
                directory.display()
            );
            all_there = false;
        }
    }
    if all_there {
        writeln!(
            directives,
            "cargo:rustc-env=TROGONAI_EMBEDDED_TOOL_COMPONENTS={}",
            directory.display()
        )?;
        writeln!(directives, "cargo:rustc-cfg=trogonai_embedded_tool_components")?;
    }

    // The `run_check` component comes from the same directory. A release
    // names that directory and so must carry it; any other build carries it
    // once `mise run harness:components` has built it.
    writeln!(directives, "cargo:rustc-check-cfg=cfg(trogonai_embedded_check_tool)")?;
    let check_tool = directory.join(CHECK_TOOL_COMPONENT);
    writeln!(directives, "cargo:rerun-if-changed={}", check_tool.display())?;
    if check_tool.is_file() {
        writeln!(
            directives,
            "cargo:rustc-env=TROGONAI_EMBEDDED_CHECK_TOOL={}",
            check_tool.display()
        )?;
        writeln!(directives, "cargo:rustc-cfg=trogonai_embedded_check_tool")?;
    } else {
        assert!(
            !required,
            "{EMBED_TOOLS_VARIABLE} names {} but it has no {CHECK_TOOL_COMPONENT}; run mise run harness:components",
            directory.display()
        );
    }

    // Their precompiled code, from the directory a release names. Only a
    // release names it, having just compiled it from these same components:
    // a binary trusts embedded precompiled code as its own machine code, so a
    // stale copy left in a shared directory must never be picked up.
    writeln!(
        directives,
        "cargo:rerun-if-env-changed={EMBED_PRECOMPILED_TOOLS_VARIABLE}"
    )?;
    writeln!(
        directives,
        "cargo:rustc-check-cfg=cfg(trogonai_embedded_precompiled_tool_components)"
    )?;
    if let Some(precompiled) = std::env::var_os(EMBED_PRECOMPILED_TOOLS_VARIABLE).filter(|path| !path.is_empty()) {
        assert!(
            required,
            "{EMBED_PRECOMPILED_TOOLS_VARIABLE} is set without {EMBED_TOOLS_VARIABLE}, the components it was compiled from"
        );
        let precompiled = std::path::absolute(precompiled).expect("the precompiled path resolves");
        for name in TOOL_COMPONENTS.iter().chain([&CHECK_TOOL_COMPONENT]) {
            let path = precompiled.join(name).with_extension("cwasm");
            writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
            assert!(
                path.is_file(),
                "{EMBED_PRECOMPILED_TOOLS_VARIABLE} names {} but it has no {}",
                precompiled.display(),
                path.display()
            );
        }
        writeln!(
            directives,
            "cargo:rustc-env=TROGONAI_EMBEDDED_PRECOMPILED_TOOL_COMPONENTS={}",
            precompiled.display()
        )?;
        writeln!(
            directives,
            "cargo:rustc-cfg=trogonai_embedded_precompiled_tool_components"
        )?;
    }

    writeln!(directives, "cargo:rerun-if-env-changed={EMBED_APPROVER_VARIABLE}")?;
    writeln!(
        directives,
        "cargo:rustc-check-cfg=cfg(trogonai_embedded_contract_approver)"
    )?;
    if let Some(path) = std::env::var_os(EMBED_APPROVER_VARIABLE).filter(|path| !path.is_empty()) {
        let path = std::path::absolute(&path).expect("the embed path resolves");
        assert!(
            path.is_file(),
            "{EMBED_APPROVER_VARIABLE} names {} but nothing is there; run mise run harness:component-contract-approver",
            path.display()
        );
        writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
        writeln!(
            directives,
            "cargo:rustc-env=TROGONAI_EMBEDDED_CONTRACT_APPROVER={}",
            path.display()
        )?;
        writeln!(directives, "cargo:rustc-cfg=trogonai_embedded_contract_approver")?;
    }

    writeln!(directives, "cargo:rerun-if-env-changed={EMBED_CHECKER_VARIABLE}")?;
    writeln!(
        directives,
        "cargo:rustc-check-cfg=cfg(trogonai_embedded_contract_checker)"
    )?;
    if let Some(path) = std::env::var_os(EMBED_CHECKER_VARIABLE).filter(|path| !path.is_empty()) {
        let path = std::path::absolute(&path).expect("the embed path resolves");
        assert!(
            path.is_file(),
            "{EMBED_CHECKER_VARIABLE} names {} but nothing is there; run mise run harness:component-contract-checker",
            path.display()
        );
        writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
        writeln!(
            directives,
            "cargo:rustc-env=TROGONAI_EMBEDDED_CONTRACT_CHECKER={}",
            path.display()
        )?;
        writeln!(directives, "cargo:rustc-cfg=trogonai_embedded_contract_checker")?;
    }

    writeln!(directives, "cargo:rerun-if-env-changed={EMBED_VARIABLE}")?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(trogonai_embedded_herdr_hook)")?;
    if let Some(path) = std::env::var_os(EMBED_VARIABLE).filter(|path| !path.is_empty()) {
        let path = std::path::absolute(&path).expect("the embed path resolves");
        assert!(
            path.is_file(),
            "{EMBED_VARIABLE} names {} but nothing is there; run mise run harness:component-herdr-hook",
            path.display()
        );
        writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
        writeln!(
            directives,
            "cargo:rustc-env=TROGONAI_EMBEDDED_HERDR_HOOK={}",
            path.display()
        )?;
        writeln!(directives, "cargo:rustc-cfg=trogonai_embedded_herdr_hook")?;
    }

    writeln!(directives, "cargo:rerun-if-env-changed={OTLP_EXPORTER_VARIABLE}")?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(trogonai_embedded_otlp_exporter)")?;
    if let Some(path) = std::env::var_os(OTLP_EXPORTER_VARIABLE).filter(|path| !path.is_empty()) {
        let path = std::path::absolute(&path).expect("the embed path resolves");
        assert!(
            path.is_file(),
            "{OTLP_EXPORTER_VARIABLE} names {} but nothing is there; run mise run harness:component-otlp-exporter",
            path.display()
        );
        writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
        writeln!(
            directives,
            "cargo:rustc-env=TROGONAI_EMBEDDED_OTLP_EXPORTER={}",
            path.display()
        )?;
        writeln!(directives, "cargo:rustc-cfg=trogonai_embedded_otlp_exporter")?;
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
