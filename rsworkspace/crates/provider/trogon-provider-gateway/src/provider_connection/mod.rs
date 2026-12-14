//! Provider Connection domain and its native credential release adapter.
//!
//! Dispatch authenticates and authorizes the caller, resolves and verifies the
//! trusted validation receipt, and enforces the positive expected revision on
//! every command after registration. The decider only sees the resulting typed
//! facts; it performs no provider I/O, secret resolution, or clock reads.

pub mod commands;
pub mod credential_release;
pub mod history;
pub mod management;
pub mod transport;
pub mod validation;

#[cfg(test)]
mod tests;
