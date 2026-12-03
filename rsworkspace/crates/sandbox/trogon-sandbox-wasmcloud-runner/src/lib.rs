//! Guest component serving `POST /run` for the wasmCloud sandbox.
//!
//! It runs the composed `wasi:cli/run` guest once, reads what the stdio
//! component captured, and answers with a small JSON document. The pure
//! pieces (routing, token check, base64, JSON) live in their own modules so
//! they run under plain `cargo test` on the host.

#![deny(unsafe_code)]

mod base64;
#[allow(unsafe_code, reason = "wit-bindgen generates the canonical ABI glue")]
mod bindings;
mod component;
mod constants;
mod decision;
mod exit_status;
mod request_facts;
mod run_response;
mod token;
