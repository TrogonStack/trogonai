//! The code-mode claims, against djs.
//!
//! djs is built into the agent, so these run on every `cargo test`; the same
//! claims run against the QuickJS component in `script_sandbox.rs`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::OnceLock;

use trogonai_harness_script_djs::DjsScriptSandbox;

#[macro_use]
#[path = "support/script_sandbox_claims.rs"]
mod claims;

fn sandbox() -> &'static DjsScriptSandbox {
    static SANDBOX: OnceLock<DjsScriptSandbox> = OnceLock::new();
    SANDBOX.get_or_init(|| DjsScriptSandbox::new().expect("the djs setup builds"))
}

script_sandbox_claims!();
