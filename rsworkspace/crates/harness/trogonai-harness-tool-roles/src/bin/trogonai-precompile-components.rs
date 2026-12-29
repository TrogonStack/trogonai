//! Precompiles components for a release, so the binary that carries them
//! loads them without compiling.
//!
//! `trogonai-precompile-components <target> <out-dir> <component.wasm>...`
//! writes `<out-dir>/<name>.cwasm` for each component, compiled for the Rust
//! target triple `<target>` with baseline CPU features. The hosted ACP guest
//! uses fuel metering. Tool components use epoch interruption.

use std::path::{Path, PathBuf};

use anyhow::Context;
use trogonai_harness_tool_roles::{precompile_component, precompile_metered_component};

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "the written paths are the program's output")
)]
fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let usage = "usage: trogonai-precompile-components <target> <out-dir> <component.wasm>...";
    let target = args.next().context(usage)?;
    let target = target.to_str().context("the target triple is not UTF-8")?.to_owned();
    let out = PathBuf::from(args.next().context(usage)?);
    let components: Vec<PathBuf> = args.map(PathBuf::from).collect();
    anyhow::ensure!(!components.is_empty(), "{usage}");
    std::fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;
    for component in &components {
        let written = precompile(&target, &out, component)
            .with_context(|| format!("precompiling {} for {target}", component.display()))?;
        println!("{}", written.display());
    }
    Ok(())
}

fn precompile(target: &str, out: &Path, component: &Path) -> anyhow::Result<PathBuf> {
    let wasm = std::fs::read(component)?;
    let stem = component.file_stem().context("the component path names no file")?;
    let written = out.join(stem).with_extension("cwasm");
    let code = if is_hosted_guest(component) {
        precompile_metered_component(&wasm, Some(target))?
    } else {
        precompile_component(&wasm, Some(target))?
    };
    std::fs::write(&written, code)?;
    Ok(written)
}

fn is_hosted_guest(component: &Path) -> bool {
    component
        .file_name()
        .is_some_and(|name| name == "trogonai-hosted-acp.wasm")
}

#[test]
fn only_the_hosted_guest_uses_fuel_metering() {
    assert!(is_hosted_guest(Path::new("components/trogonai-hosted-acp.wasm")));
    for other in [
        "trogonai-hosted-acp-tool.wasm",
        "trogonai-hosted-acp.cwasm",
        "trogonai-hosted-acp.wasm/trogonai-check-tool.wasm",
        "trogonai-core.wasm",
    ] {
        assert!(!is_hosted_guest(Path::new(other)), "{other}");
    }
}
