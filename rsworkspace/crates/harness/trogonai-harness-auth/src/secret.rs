//! Bytes that are worth overwriting before they are given back.
//!
//! The type itself moved down to `trogonai-harness-types` when MCP's OAuth credentials needed
//! the same protection and could not reach `trogonai-harness-auth` to get it. This is the name
//! `trogonai-harness-auth` knows it by.

pub use trogonai_harness_types::SecretBytes;
