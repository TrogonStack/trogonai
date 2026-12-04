/// One byte over the host's `MAX_MULTIPLEXER_LINE_BYTES`
/// (`component_roles::hook` in the wasmtime host), which a guest
/// cannot import.
pub(crate) const OVERSIZED_LINE_BYTES: usize = 16 * 1024 + 1;
