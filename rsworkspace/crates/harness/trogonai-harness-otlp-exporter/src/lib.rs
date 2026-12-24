#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! The `otlp-exporter` component: the agent's records, shipped as OTLP/HTTP.
//!
//! The harness records what it did and never exports it; an application that
//! wants its telemetry in an OpenTelemetry backend loads this component and
//! hands it the records. It turns them into spans, events and cumulative
//! metrics, encodes them as OTLP protobuf and posts them to the configured endpoints,
//! retrying only what the OTLP specification says to retry.
//!
//! Everything but the component boundary is plain Rust: [`exporter`] keeps
//! the state, [`spans`] and [`metrics`] build and encode, [`retry`] decides
//! when to try again. The `guest` module, built only for `wasm32`, converts
//! the WIT records and drives `wasi:http`.

#![deny(unsafe_code)]

pub mod constants;
pub mod conventions;
pub mod exporter;
pub mod logs;
pub mod metrics;
pub mod model;
pub mod otlp;
pub mod proto;
pub mod retry;
pub mod semconv;
pub mod spans;

#[cfg(target_arch = "wasm32")]
mod guest;
