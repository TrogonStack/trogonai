//! Crate-wide constants.

/// Path to this crate's `wit/` directory.
///
/// `wit_bindgen::generate!` and `wasmtime::component::bindgen!`'s `path:` field resolve
/// relative to the manifest directory of whichever crate is compiling when the macro expands,
/// not this crate's. The `export_decider!` macro (in `trogon-decider-guest-macros`) reads this
/// constant at macro-expansion time and resolves it from the compilation working directory.
/// Cargo supplies an absolute manifest path; Bazel overrides it with a package-relative path so
/// the value stays valid across runners with different cache locations.
pub const WIT_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/wit");
