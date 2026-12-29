//! Components a binary carries, with the code a release compiled from them
//! ahead of time, so loading one does not compile it.
//!
//! Every engine that loads a carried component (the tool roles, the contract
//! checker and approver, the hook and the OTLP exporter) is built from
//! [`component_engine_config`], so code precompiled once for that
//! configuration (`trogonai_harness_tool_roles::precompile_component`) loads
//! on any of them. The hosted ACP engine replaces epoch interruption with
//! fuel metering and needs code precompiled with that same change.
//! Wasmtime checks its version, the engine's settings, the
//! target and the CPU features before it accepts precompiled code, and refuses
//! a mismatch with an error; the component is then compiled from its `.wasm`.
//!
//! Precompiled code is trusted as machine code: Wasmtime only lightly checks
//! it, and other bytes could run anything. So only bytes as trusted as the
//! program itself, such as ones compiled into the binary from the same release
//! build, are taken; see [`EmbeddedComponent::with_precompiled`].

use wasmtime::component::Component;
use wasmtime::{Config, Engine, Precompiled};

/// The default settings for component engines in the harness:
/// component-model async, and epoch interruption so a deadline stops a guest
/// that never yields.
#[must_use]
pub fn component_engine_config() -> Config {
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    config.epoch_interruption(true);
    config
}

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
    /// `precompiled` must be what Wasmtime's `Engine::precompile_component` made from this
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

    /// Its `.wasm`.
    #[must_use]
    pub const fn wasm(&self) -> &'a [u8] {
        self.wasm
    }

    /// Its precompiled code, when it carries some.
    #[must_use]
    pub const fn precompiled(&self) -> Option<&'a [u8]> {
        self.precompiled
    }

    /// Its precompiled code loaded on `engine`, or `None` when it carries none
    /// or Wasmtime refuses it, so the caller compiles the `.wasm` instead.
    #[must_use]
    pub fn load_precompiled(&self, engine: &Engine) -> Option<Component> {
        let precompiled = self.precompiled?;
        deserialize(engine, precompiled)
            .inspect_err(|error| {
                tracing::debug!(
                    component = self.name,
                    error = %format!("{error:#}"),
                    "precompiled component refused; compiling it"
                );
            })
            .ok()
    }
}

/// A component to load: a `.wasm` read at run time, or one the binary carries
/// with any precompiled code a release made for it.
#[derive(Clone, Debug)]
pub enum ComponentCode {
    /// A `.wasm` read at run time, compiled when it loads.
    Read(Vec<u8>),
    /// A component the binary carries.
    Embedded(EmbeddedComponent<'static>),
}

impl ComponentCode {
    /// The component, from its precompiled code when it carries code Wasmtime
    /// accepts on `engine`, otherwise compiled from its `.wasm`.
    ///
    /// # Errors
    ///
    /// Returns why the `.wasm` does not compile.
    pub fn load(&self, engine: &Engine) -> wasmtime::Result<Component> {
        match self {
            Self::Read(wasm) => Component::new(engine, wasm),
            Self::Embedded(embedded) => match embedded.load_precompiled(engine) {
                Some(component) => Ok(component),
                None => Component::new(engine, embedded.wasm()),
            },
        }
    }
}

impl From<Vec<u8>> for ComponentCode {
    fn from(wasm: Vec<u8>) -> Self {
        Self::Read(wasm)
    }
}

impl From<EmbeddedComponent<'static>> for ComponentCode {
    fn from(embedded: EmbeddedComponent<'static>) -> Self {
        Self::Embedded(embedded)
    }
}

fn deserialize(engine: &Engine, precompiled: &[u8]) -> wasmtime::Result<Component> {
    // A `.wasm` or a precompiled module is refused here, before the unsafe call.
    if Engine::detect_precompiled(precompiled) != Some(Precompiled::Component) {
        return Err(wasmtime::Error::msg("not a precompiled component"));
    }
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
