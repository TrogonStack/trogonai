//! Embeds the read and search tool components the native host serves.
//!
//! The components come from the directory `TROGONAI_AGENT_EMBED_TOOL_COMPONENTS`
//! names, or else from the workspace's `target/components`, where
//! `mise run components` builds them. A build that finds them all serves
//! `read_file`, `list_files`, `grep_files` and `glob_files`; one that does not
//! still compiles, and a session it opens is refused with that reason rather
//! than given file access by any other route.

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

#[path = "src/constants.rs"]
mod constants;

use constants::{EMBED_VARIABLE, FILE_TOOL_COMPONENTS};

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A build script reads the environment Cargo hands it; there is no injected environment to read through."
    )
)]
fn main() -> io::Result<()> {
    let mut directives = io::stdout().lock();
    writeln!(directives, "cargo:rerun-if-env-changed={EMBED_VARIABLE}")?;
    writeln!(
        directives,
        "cargo:rustc-check-cfg=cfg(trogonai_sdk_embedded_file_tools)"
    )?;
    let directory = std::env::var_os(EMBED_VARIABLE)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            // Read at run time: a build script compiled in one checkout can be
            // reused by another sharing its target directory, and `env!`
            // would keep pointing at the first.
            let manifest = std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default();
            std::path::Path::new(&manifest).join("../../../target/components")
        });
    let directory = std::path::absolute(&directory)?;
    writeln!(
        directives,
        "cargo:rustc-check-cfg=cfg(trogonai_sdk_embedded_write_tool)"
    )?;
    let write_tool = directory.join("trogonai-write-tool.wasm");
    writeln!(directives, "cargo:rerun-if-changed={}", write_tool.display())?;
    let mut all_there = true;
    for name in FILE_TOOL_COMPONENTS {
        let path = directory.join(name);
        writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
        all_there &= path.is_file();
    }
    if all_there {
        // The compiler reads copies: Bazel gives it this script's output, and the
        // components themselves only to this script.
        let copies = PathBuf::from(std::env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("cargo sets OUT_DIR"))?);
        if write_tool.is_file() {
            fs::write(copies.join("trogonai-write-tool.wasm"), fs::read(write_tool)?)?;
            writeln!(directives, "cargo:rustc-cfg=trogonai_sdk_embedded_write_tool")?;
        }
        for name in FILE_TOOL_COMPONENTS {
            // Not `fs::copy`, which would carry over a read-only mode and fail the next run.
            fs::write(copies.join(name), fs::read(directory.join(name))?)?;
        }
        writeln!(
            directives,
            "cargo:rustc-env=TROGONAI_SDK_EMBEDDED_FILE_TOOLS={}",
            copies.display()
        )?;
        writeln!(directives, "cargo:rustc-cfg=trogonai_sdk_embedded_file_tools")?;
    }
    Ok(())
}
