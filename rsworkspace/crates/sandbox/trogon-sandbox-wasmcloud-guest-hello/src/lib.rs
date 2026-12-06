//! A small `wasi:cli/run` guest for the wasmCloud sandbox tests.
//!
//! It prints `hello from guest` and the value of `GUEST_VAR` to stdout, prints `warn line` to
//! stderr, traps when `GUEST_TRAP` is `1` and returns an error when `GUEST_FAIL` is `1`.

#![deny(unsafe_code)]

#[allow(unsafe_code, reason = "wit-bindgen generates the canonical ABI glue")]
mod bindings;

use bindings::wasi::cli::{environment, stderr, stdout};
use bindings::{Component, wit_stream};

fn variable(env: &[(String, String)], name: &str) -> Option<String> {
    env.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
}

/// Writes `text` and closes the stream. The completion future is left unawaited: the stdio
/// component drains the stream and the runner waits for it, so the output is whole by `take`.
async fn write(to_stderr: bool, text: &str) {
    let (mut writer, reader) = wit_stream::new();
    let _done = if to_stderr {
        stderr::write_via_stream(reader)
    } else {
        stdout::write_via_stream(reader)
    };
    let _rest = writer.write_all(text.as_bytes().to_vec()).await;
    drop(writer);
}

impl bindings::exports::wasi::cli::run::Guest for Component {
    async fn run() -> Result<(), ()> {
        let env = environment::get_environment();
        let value = variable(&env, "GUEST_VAR").unwrap_or_else(|| "<unset>".to_string());
        write(false, &format!("hello from guest\nGUEST_VAR={value}\n")).await;
        write(true, "warn line\n").await;
        if variable(&env, "GUEST_TRAP").as_deref() == Some("1") {
            std::process::abort();
        }
        if variable(&env, "GUEST_FAIL").as_deref() == Some("1") {
            Err(())
        } else {
            Ok(())
        }
    }
}
