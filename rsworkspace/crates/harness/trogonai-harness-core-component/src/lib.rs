//! Headless trogonai ACP server as a WASI 0.3 component.
//!
//! The runtime lives in `trogonai-harness-guest-runtime`; this crate is the
//! `cdylib` that carries its exports.

pub use trogonai_harness_guest_runtime::*;
