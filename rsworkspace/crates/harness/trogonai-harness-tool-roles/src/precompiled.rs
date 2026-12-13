//! Tool components compiled ahead of time, so a binary that carries them does
//! not compile them when it starts.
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

use wasmtime::component::Component;
use wasmtime::{Engine, Precompiled};

use crate::{check_component_imports, engine_config, load_component_bytes};

/// A component a binary carries: its name for messages, its `.wasm`, and,
/// when the build made one, the same component precompiled.
#[derive(Clone, Copy, Debug)]
pub struct EmbeddedComponent<'a> {
    name: &'a str,
    wasm: &'a [u8],
    precompiled: Option<&'a [u8]>,
}

impl<'a> EmbeddedComponent<'a> {
    /// A component compiled from `wasm` when it is loaded.
    #[must_use]
    pub const fn new(name: &'a str, wasm: &'a [u8]) -> Self {
        Self {
            name,
            wasm,
            precompiled: None,
        }
    }

    /// The same component, loaded from `precompiled` when Wasmtime accepts it,
    /// and compiled from its `.wasm` when it does not.
    ///
    /// # Safety
    ///
    /// `precompiled` must be what [`precompile_component`] made from this
    /// component's `.wasm`, and come from a source as trusted as the program's
    /// own code, such as bytes compiled into the binary by the build that
    /// made them. Wasmtime runs precompiled code as it is: other bytes can
    /// run arbitrary code (see `wasmtime::component::Component::deserialize`).
    #[must_use]
    #[allow(
        unsafe_code,
        reason = "the caller vouches for the precompiled code, which Wasmtime cannot check"
    )]
    pub const unsafe fn with_precompiled(self, precompiled: &'a [u8]) -> Self {
        Self {
            precompiled: Some(precompiled),
            ..self
        }
    }

    /// The name the component goes by in messages.
    #[must_use]
    pub const fn name(&self) -> &'a str {
        self.name
    }

    /// Its precompiled code, when it carries some.
    #[must_use]
    pub const fn precompiled(&self) -> Option<&'a [u8]> {
        self.precompiled
    }
}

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
    let mut config = engine_config();
    if let Some(target) = target {
        config.target(target)?;
    }
    Ok(Engine::new(&config)?.precompile_component(wasm)?)
}

/// Loads `component` on `engine`, refusing a forbidden import as
/// [`load_component_bytes`] does: from its precompiled code when it has some
/// Wasmtime accepts, otherwise by compiling its `.wasm`.
pub(crate) fn load_embedded_component(engine: &Engine, component: &EmbeddedComponent<'_>) -> anyhow::Result<Component> {
    if let Some(precompiled) = component.precompiled {
        match deserialize(engine, precompiled) {
            Ok(loaded) => return check_component_imports(engine, loaded, Path::new(component.name)),
            Err(error) => tracing::debug!(
                component = component.name,
                error = %format!("{error:#}"),
                "precompiled tool component refused; compiling it"
            ),
        }
    }
    load_component_bytes(engine, component.name, component.wasm)
}

fn deserialize(engine: &Engine, precompiled: &[u8]) -> anyhow::Result<Component> {
    anyhow::ensure!(
        Engine::detect_precompiled(precompiled) == Some(Precompiled::Component),
        "not a precompiled component"
    );
    #[allow(unsafe_code, reason = "Wasmtime loads precompiled code only through an unsafe call")]
    // SAFETY: `EmbeddedComponent::with_precompiled`, the only way to set these
    // bytes, requires its caller to vouch that they are precompiled code as
    // trusted as the program. Wasmtime still refuses, with an error, code made
    // by another version, engine settings, target or CPU features.
    let component = unsafe { Component::deserialize(engine, precompiled) }?;
    Ok(component)
}

#[cfg(test)]
mod tests;
