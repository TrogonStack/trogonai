#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! A Language Server Protocol client written against host capabilities.
//!
//! It starts the language servers it was configured with through the host's
//! process capability, keeps them told about the files the runtime changes, and
//! answers [`trogonai_harness_host::LanguageServices`] from what they say. It
//! names no I/O and no runtime, so the same code runs inside the WebAssembly
//! component the native host loads and against the in-memory host in tests.

#![forbid(unsafe_code)]

pub mod config;
pub mod connection;
pub mod position;
pub mod protocol;
mod server;
pub mod service;
pub mod uri;

pub use config::{LspConfig, ServerSpec};
pub use connection::{Connection, LspError, Publication};
pub use service::{LspHost, LspService};

#[cfg(test)]
mod service_tests;
