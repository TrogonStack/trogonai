//! `contract-checker` guest: judges a task contract behind the typed
//! `trogonstack:trogonai-contract` interface.
//!
//! The agent never runs a check or reads a protected file itself. It hands the
//! contract here; this component digests the protected files through the
//! host's `workspace-read` import, compares them with the baseline it was
//! given, and only when nothing changed starts each check through the host's
//! `process` import. The host admits exactly the commands the contract names,
//! inside the workspace root, so a checker cannot run anything the contract's
//! author did not write down.
//!
//! The pattern matching and output trimming are plain modules so they are
//! tested natively; only the bindings need the component target.

#![deny(unsafe_code)]

mod constants;
pub mod glob;
pub mod output;

#[cfg(target_arch = "wasm32")]
mod guest;
