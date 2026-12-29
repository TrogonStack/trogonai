//! Headless trogonai ACP server as a WASI 0.3 component.
//!
//! The runtime lives in `trogonai-harness-guest-runtime`; this crate is the
//! `cdylib` that carries its exports. The `hosted` feature carries the
//! `hosted-acp` world instead, which imports none of that runtime's host
//! services.

#[cfg(all(feature = "export-entrypoints", not(feature = "hosted")))]
pub use trogonai_harness_guest_runtime::*;

#[cfg(feature = "hosted")]
#[allow(unsafe_code)]
mod bindings;
#[cfg(feature = "hosted")]
mod constants;
#[cfg(feature = "hosted")]
mod hosted;
