//! Rebuilds the guest when its WIT inputs change.

use std::io::{self, Write};

fn main() -> io::Result<()> {
    writeln!(io::stdout().lock(), "cargo:rerun-if-changed=../../../wit")
}
