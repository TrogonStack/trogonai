//! Whether project instruction files are read at all on this host.

/// Whether `AGENTS.md` files should be gathered from disk.
#[must_use]
pub const fn loads_project_instruction_files() -> bool {
    !cfg!(target_arch = "wasm32")
}

#[cfg(test)]
mod tests;
