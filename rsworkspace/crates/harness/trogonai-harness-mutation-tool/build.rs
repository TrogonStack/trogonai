//! Rebuilds the guest when its WIT inputs change, and selects the one tool it
//! builds.
//!
//! One component serves exactly one tool, chosen by feature. The features are
//! not additive, so a workspace build with every feature on still needs a
//! single answer: `copy-file`, then `rename-file`, `delete-file`,
//! `create-folder` and `edit`, and none of them selects `write_file`. Emitting
//! one `tool_*` cfg keeps the source from spelling that precedence out at
//! every gate.

use std::io::{self, Write};

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A build script reads the feature environment Cargo hands it; there is no injected environment to read through."
    )
)]
fn main() -> io::Result<()> {
    let mut directives = io::stdout().lock();
    writeln!(directives, "cargo:rerun-if-changed=../../../wit")?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(tool_write)")?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(tool_edit)")?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(tool_create_folder)")?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(tool_delete_file)")?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(tool_rename_file)")?;
    writeln!(directives, "cargo:rustc-check-cfg=cfg(tool_copy_file)")?;
    let enabled = |feature: &str| std::env::var_os(format!("CARGO_FEATURE_{feature}")).is_some();
    let tool = if enabled("COPY_FILE") {
        "tool_copy_file"
    } else if enabled("RENAME_FILE") {
        "tool_rename_file"
    } else if enabled("DELETE_FILE") {
        "tool_delete_file"
    } else if enabled("CREATE_FOLDER") {
        "tool_create_folder"
    } else if enabled("EDIT") {
        "tool_edit"
    } else {
        "tool_write"
    };
    writeln!(directives, "cargo:rustc-cfg={tool}")
}
