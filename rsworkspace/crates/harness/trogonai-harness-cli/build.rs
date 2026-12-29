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
//! so it loads them without compiling. The same directory holds the code for
//! each host-native component the release embeds (`<stem>.cwasm`, such as
//! `trogonai-contract-checker.cwasm`). Code a host cannot run, such as code
//! compiled for CPU features it lacks, is compiled from the component instead.
//!
//! The tests that run a file tool load the components
//! `trogonai_harness_tool_roles::test_components` reads: the directory
//! `TROGONAI_HARNESS_COMPONENTS_DIR` names, or else the workspace's
//! `target/components`. When any is missing this sets
//! `trogonai_missing_tool_components`, and each of those
//! tests is `#[cfg_attr(trogonai_missing_tool_components, ignore = "..")]`, so
//! it lands in the ignored column rather than failing or passing unrun.
//! `trogonai_missing_check_tool` does the same for the `run_check` component,
//! which `mise run harness:file-tool-components` does not build.
//!
//! Bazel also sets `TROGONAI_EXACT_TOOL_COMPONENTS`, and then a file in that
//! directory that is not one of those components or the `run_check` one fails
//! the build.

#![expect(
    clippy::expect_used,
    reason = "a build script stops the build by panicking with the step that failed"
)]

use std::io::{self, Write};

#[path = "src/constants.rs"]
mod constants;

use constants::{
    CHECK_TOOL_COMPONENT, EMBED_APPROVER_VARIABLE, EMBED_CHECKER_VARIABLE, EMBED_HOSTED_ACP_VARIABLE,
    EMBED_PRECOMPILED_TOOLS_VARIABLE, EMBED_TOOLS_VARIABLE, EMBED_VARIABLE, OTLP_EXPORTER_VARIABLE, TOOL_COMPONENTS,
    missing_tool_components, missing_tool_components_message,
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
    // Read at run time: a build script compiled in one checkout can be reused
    // by another sharing its target directory, and `env!` would keep pointing
    // at the first.
    let workspace_components = std::path::Path::new(&std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"))
        .join("../../../target/components");
    let named = std::env::var_os(EMBED_TOOLS_VARIABLE).filter(|path| !path.is_empty());
    let required = named.is_some();
    let directory = named.map_or_else(|| workspace_components.clone(), std::path::PathBuf::from);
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
    let precompiled = std::env::var_os(EMBED_PRECOMPILED_TOOLS_VARIABLE)
        .filter(|path| !path.is_empty())
        .map(|path| std::path::absolute(path).expect("the precompiled path resolves"));
    if let Some(precompiled) = &precompiled {
        assert!(
            required,
            "{EMBED_PRECOMPILED_TOOLS_VARIABLE} is set without {EMBED_TOOLS_VARIABLE}, the components it was compiled from"
        );
        for name in TOOL_COMPONENTS.iter().chain([&CHECK_TOOL_COMPONENT]) {
            require_precompiled(&mut directives, precompiled, name)?;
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

    // The host-native components a release carries, each with its
    // precompiled code when the release made it.
    for (variable, key) in [
        (EMBED_APPROVER_VARIABLE, "contract_approver"),
        (EMBED_CHECKER_VARIABLE, "contract_checker"),
        (EMBED_VARIABLE, "herdr_hook"),
        (EMBED_HOSTED_ACP_VARIABLE, "hosted_acp"),
        (OTLP_EXPORTER_VARIABLE, "otlp_exporter"),
    ] {
        let path = std::env::var_os(variable).filter(|path| !path.is_empty());
        embed_component(&mut directives, variable, path, key, precompiled.as_deref())?;
    }

    // What the file-tool tests load, which is not what a release embeds: a
    // release names its own directory, which those tests never read.
    writeln!(directives, "cargo:rerun-if-env-changed=TROGONAI_HARNESS_COMPONENTS_DIR")?;
    writeln!(
        directives,
        "cargo:rustc-check-cfg=cfg(trogonai_missing_tool_components)"
    )?;
    let test_components =
        std::env::var_os("TROGONAI_HARNESS_COMPONENTS_DIR").map_or(workspace_components, std::path::PathBuf::from);
    for name in TOOL_COMPONENTS {
        writeln!(
            directives,
            "cargo:rerun-if-changed={}",
            test_components.join(name).display()
        )?;
    }
    // A run that must not skip those tests sets this, and then a missing
    // component fails the build instead.
    writeln!(
        directives,
        "cargo:rerun-if-env-changed=TROGONAI_REQUIRE_TOOL_COMPONENTS"
    )?;
    let missing = missing_tool_components(&test_components);
    if !missing.is_empty() {
        assert!(
            std::env::var_os("TROGONAI_REQUIRE_TOOL_COMPONENTS").is_none(),
            "{}",
            missing_tool_components_message(&test_components, &missing)
        );
        writeln!(directives, "cargo:rustc-cfg=trogonai_missing_tool_components")?;
    }
    writeln!(directives, "cargo:rustc-check-cfg=cfg(trogonai_missing_check_tool)")?;
    let test_check_tool = test_components.join(CHECK_TOOL_COMPONENT);
    writeln!(directives, "cargo:rerun-if-changed={}", test_check_tool.display())?;
    if !test_check_tool.is_file() {
        writeln!(directives, "cargo:rustc-cfg=trogonai_missing_check_tool")?;
    }
    // Only Bazel sets this: its directory is built from labels copied out of
    // the list, while cargo's `target/components` holds every component.
    writeln!(directives, "cargo:rerun-if-env-changed=TROGONAI_EXACT_TOOL_COMPONENTS")?;
    if std::env::var_os("TROGONAI_EXACT_TOOL_COMPONENTS").is_some() {
        let unlisted = unlisted_components(&test_components)?;
        assert!(
            unlisted.is_empty(),
            "`release_tool_components` in crates/harness/BUILD.bazel holds {unlisted:?}, which tool_components/constants.rs does not list"
        );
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

/// The files in `directory` that are neither a tool component nor the
/// `run_check` one, which a release carries beside them.
fn unlisted_components(directory: &std::path::Path) -> io::Result<Vec<std::ffi::OsString>> {
    let mut unlisted = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let name = entry?.file_name();
        if !TOOL_COMPONENTS
            .iter()
            .chain([&CHECK_TOOL_COMPONENT])
            .any(|listed| name == *listed)
        {
            unlisted.push(name);
        }
    }
    Ok(unlisted)
}

/// Embeds the host-native component `variable` names, as
/// `TROGONAI_EMBEDDED_<KEY>` under the `trogonai_embedded_<key>` cfg, and
/// requires its `trogonai-<key>.cwasm` in `precompiled` when a release made
/// precompiled code.
fn embed_component(
    directives: &mut impl Write,
    variable: &str,
    path: Option<std::ffi::OsString>,
    key: &str,
    precompiled: Option<&std::path::Path>,
) -> io::Result<()> {
    let dashed = key.replace('_', "-");
    writeln!(directives, "cargo:rerun-if-env-changed={variable}")?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(trogonai_embedded_{key})")?;
    let Some(path) = path else {
        return Ok(());
    };
    let path = std::path::absolute(&path).expect("the embed path resolves");
    assert!(
        path.is_file(),
        "{variable} names {} but nothing is there; run mise run harness:component-{dashed}",
        path.display()
    );
    writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
    writeln!(
        directives,
        "cargo:rustc-env=TROGONAI_EMBEDDED_{}={}",
        key.to_uppercase(),
        path.display()
    )?;
    writeln!(directives, "cargo:rustc-cfg=trogonai_embedded_{key}")?;
    if let Some(precompiled) = precompiled {
        require_precompiled(directives, precompiled, &format!("trogonai-{dashed}"))?;
    }
    Ok(())
}

/// Requires `<name>.cwasm` in the release's `precompiled` directory, so a
/// release never ships a component it forgot to precompile.
fn require_precompiled(directives: &mut impl Write, precompiled: &std::path::Path, name: &str) -> io::Result<()> {
    let path = precompiled.join(name).with_extension("cwasm");
    writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
    assert!(
        path.is_file(),
        "{EMBED_PRECOMPILED_TOOLS_VARIABLE} names {} but it has no {}",
        precompiled.display(),
        path.display()
    );
    Ok(())
}
