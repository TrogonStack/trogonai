//! The one way a test in this crate names the `trogonai-agent` binary it launches.
#![allow(clippy::expect_used)]

use std::sync::LazyLock;

/// The binary under test, as an absolute path.
///
/// Bazel names it relative to the directory the test starts in, which does not
/// resolve for a child given another working directory.
pub fn path() -> &'static str {
    static PATH: LazyLock<String> = LazyLock::new(|| {
        std::path::absolute(env!("CARGO_BIN_EXE_trogonai-agent"))
            .expect("the binary path resolves against the working directory")
            .into_os_string()
            .into_string()
            .expect("the binary path is UTF-8")
    });
    &PATH
}
