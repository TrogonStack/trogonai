//! Guest component that buffers the stdout and stderr of a composed
//! `wasi:cli/run` guest, capped, and hands them to the runner through the
//! `capture` interface. It also serves the guest's `wasi:cli/environment`
//! with the run token removed.

#![deny(unsafe_code)]

#[allow(unsafe_code, reason = "wit-bindgen generates the canonical ABI glue")]
mod bindings;
mod capped_buffer;
mod component;
mod constants;
mod env_filter;
mod environment;
mod pending_stream;
mod state;
mod stream_kind;
