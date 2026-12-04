//! Rebuilds the guest when its WIT inputs change.

use std::io::{self, Write};

fn main() -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(
        out,
        r#"cargo:rustc-check-cfg=cfg(feature, values("export-entrypoints"))"#
    )?;
    writeln!(out, "cargo:rerun-if-changed=../../../wit")
}
