//! Components compiled ahead of time, so a binary that carries them does not
//! compile them when it starts.
//!
//! [`precompile_component`] compiles a component the way [`crate::engine`]
//! would, for a named target triple and its baseline CPU features, so the code
//! runs on any machine of that triple. A binary carries the result beside the
//! `.wasm` it came from, as an [`EmbeddedComponent`]. Loading tries the
//! precompiled code first and compiles the `.wasm` when Wasmtime refuses it,
//! such as after a Wasmtime upgrade or an engine setting changed: Wasmtime
//! checks its version, the engine's settings, the target and the CPU features
//! before it accepts precompiled code, and refuses a mismatch with an error.
//!
//! Precompiled code is trusted as machine code: Wasmtime only lightly checks
//! it, and other bytes could run anything. So only bytes as trusted as the
//! program itself, such as ones compiled into the binary from the same release
//! build, are taken; see [`EmbeddedComponent::with_precompiled`].

use std::path::Path;

use trogonai_harness_host_native::EmbeddedComponent;
use wasmtime::component::Component;
use wasmtime::{Config, Engine};

use crate::{check_component_imports, engine_config, load_component_bytes, metered_engine_config};

/// Compiles the component `wasm` for `target`, a Rust target triple such as
/// `x86_64-unknown-linux-gnu`, as [`crate::engine`] would compile it there.
///
/// Naming the target keeps the build machine's CPU features out of the code,
/// so it runs on every machine of that triple; a release always names it.
/// `None` compiles for this machine and its CPU features.
///
/// # Errors
///
/// Returns why the target is unknown or the component does not compile.
pub fn precompile_component(wasm: &[u8], target: Option<&str>) -> anyhow::Result<Vec<u8>> {
    precompile(engine_config(), wasm, target)
}

/// Compiles a guest for [`crate::metered_engine`] with fuel accounting.
/// The target follows the same rules as [`precompile_component`].
///
/// # Errors
///
/// Returns why the target is unknown or the component does not compile.
pub fn precompile_metered_component(wasm: &[u8], target: Option<&str>) -> anyhow::Result<Vec<u8>> {
    precompile(metered_engine_config(), wasm, target)
}

fn precompile(mut config: Config, wasm: &[u8], target: Option<&str>) -> anyhow::Result<Vec<u8>> {
    if let Some(target) = target {
        config.target(target)?;
    }
    Ok(Engine::new(&config)?.precompile_component(wasm)?)
}

/// Loads the embedded code when compatible with `engine` and compiles the
/// original WebAssembly otherwise. Both paths enforce the same import policy.
///
/// # Errors
///
/// Returns an error if the component cannot load or imports a forbidden interface.
pub fn load_embedded_component(engine: &Engine, component: &EmbeddedComponent<'_>) -> anyhow::Result<Component> {
    match component.load_precompiled(engine) {
        Some(loaded) => check_component_imports(engine, loaded, Path::new(component.name())),
        None => load_component_bytes(engine, component.name(), component.wasm()),
    }
}

#[cfg(test)]
mod tests;
