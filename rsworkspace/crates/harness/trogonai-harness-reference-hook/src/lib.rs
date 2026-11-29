//! Offline lifecycle reference with deterministic rewrites and failures.
//!
//! With the `status` feature it binds `status-hook` instead and reports to the
//! multiplexer pane the host granted, handing any refusal back as a handler
//! failure so a test can see exactly what the guest was told.

#[allow(unsafe_code)]
mod bindings;
#[allow(unsafe_code)]
mod component;
#[cfg(feature = "status")]
mod constants;
#[cfg(feature = "status")]
mod status;
