//! A `wasi:cli/run` guest that reports what its environment holds through its exit.
//!
//! `run` returns `ok` only when `GUEST_VAR` is present and `TROGON_RUN_TOKEN` is absent. It writes
//! nothing and imports only `wasi:cli/environment`.

#![deny(unsafe_code)]

#[allow(unsafe_code, reason = "wit-bindgen generates the canonical ABI glue")]
mod bindings;

use bindings::Component;
use bindings::wasi::cli::environment;

impl bindings::exports::wasi::cli::run::Guest for Component {
    async fn run() -> Result<(), ()> {
        let env = environment::get_environment();
        let has = |name: &str| env.iter().any(|(key, _)| key == name);
        if has("GUEST_VAR") && !has("TROGON_RUN_TOKEN") {
            Ok(())
        } else {
            Err(())
        }
    }
}
