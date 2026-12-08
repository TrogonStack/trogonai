//! The setup script is JavaScript held in a Rust string, so nothing but
//! building the snapshot proves it still parses.

#![allow(clippy::panic)]

use trogonai_harness_script_djs::DjsScriptSandbox;

#[test]
fn the_setup_script_builds_into_a_snapshot() {
    if let Err(message) = DjsScriptSandbox::new() {
        panic!("the setup script no longer builds: {message}");
    }
}
