//! `http-tool` guest: `web_fetch` reads one page through the `wasi:http`
//! client and reports it as untrusted text.
//!
//! The guest only asks. The host decides which schemes and hosts may leave the
//! process, and bounds the response size and the wall time of every request.
//! The guest does not follow redirects: it reports where one leads, and the
//! next fetch is a new request the host gates on its own.

#![deny(unsafe_code)]

#[allow(
    unsafe_code,
    clippy::result_large_err,
    reason = "wit-bindgen generates the large `CallError` the export contract returns"
)]
mod bindings;

mod constants;
