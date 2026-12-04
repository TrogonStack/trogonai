//! Constants for the `storage` module.

pub(super) const MAX_VALUE_BYTES: usize = 8 * 1024 * 1024;

/// The records `config-store` holds, and the only ids a `set` may name.
///
/// `model` is the gateway model id; `core` is the JSON document
/// `{"defaultModel": <model>}` and names the same setting, so writing either
/// rewrites both; `mode` is the permission mode, `auto`, `ask`, or `full-access`. Anything
/// else reads as absent and is refused on write with `not-found`.
pub const CONFIG_IDS: [&str; 3] = ["core", "model", "mode"];
