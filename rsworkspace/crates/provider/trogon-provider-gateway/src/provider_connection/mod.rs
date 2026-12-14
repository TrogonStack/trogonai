//! Pure Provider Connection decider for one stream per connection.
//!
//! Dispatch authenticates and authorizes the caller, resolves and verifies the
//! trusted validation receipt, and enforces the positive expected revision on
//! every command after registration. The decider only sees the resulting typed
//! facts; it performs no provider I/O, secret resolution, or clock reads.

pub mod commands;

#[cfg(test)]
mod tests;
