//! The code-mode claims, against the real QuickJS component.
//!
//! These need `target/components/trogonai-script-sandbox.wasm`, which
//! `mise run harness:component-script-sandbox` builds with wasi-sdk. They are ignored by
//! default for that reason; run them with `--ignored` after building it. The
//! same claims run against djs, unignored, in `script_sandbox_djs.rs`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::OnceLock;

use trogonai_harness_host_native::script_sandbox::WasmScriptSandbox;

#[macro_use]
#[path = "support/script_sandbox_claims.rs"]
mod claims;

const NEEDS: &str =
    "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox";

fn sandbox() -> &'static WasmScriptSandbox {
    static SANDBOX: OnceLock<WasmScriptSandbox> = OnceLock::new();
    SANDBOX.get_or_init(|| {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/components/trogonai-script-sandbox.wasm");
        WasmScriptSandbox::from_file(&path).expect(NEEDS)
    })
}

script_sandbox_claims!(#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]);
