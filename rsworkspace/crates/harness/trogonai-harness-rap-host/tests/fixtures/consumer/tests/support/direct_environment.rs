//! Runs a fixture test in a child process that has no proxy variables.
//!
//! The native transport honours the standard proxy variables, so a fixture
//! that inherits them could route its loopback traffic through a proxy. The
//! tests still assert that their own process has none of these variables. When
//! the caller's environment sets them (a corporate proxy, a cloud sandbox), the
//! test re-runs itself in a child of the same test executable with the
//! variables removed by name, and the assertion runs in that child.

use std::process::Command;

/// Proxy variables a fixture process must not inherit.
pub(crate) const PROXY_VARIABLES: [&str; 6] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];

/// Re-runs the current test in a proxy-free child when this process has any
/// proxy variable.
///
/// Returns `true` once that child has run exactly this test and passed; the
/// caller must then return without running its body. Returns `false` when this
/// process is already proxy-free and the caller should run the test itself.
pub(crate) fn delegated_to_direct_child() -> bool {
    if PROXY_VARIABLES.iter().all(|name| std::env::var_os(name).is_none()) {
        return false;
    }
    let current = std::thread::current();
    let test = current.name().expect("libtest names each test thread after its test");
    let executable = std::env::current_exe().expect("test executable path");
    let mut command = Command::new(executable);
    command.args(["--exact", test, "--nocapture", "--test-threads=1"]);
    for name in PROXY_VARIABLES {
        command.env_remove(name);
    }
    let output = command.output().expect("proxy-free fixture child spawn");
    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "proxy-free fixture child failed: {test}");
    assert!(
        stdout.contains("test result: ok. 1 passed"),
        "proxy-free fixture child must run exactly {test}"
    );
    true
}
