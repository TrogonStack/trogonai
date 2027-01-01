//! Explicit native loading of `model-call-plugin` WebAssembly components for SDK profiles.
//!
//! Loaded components import only `trogonstack:trogonai-model-call/types@0.1.0`
//! and run in fresh fuel- and memory-bounded instances. [`LocalModelCall::plugin`]
//! withholds conversation excerpts by default; callers must opt in explicitly
//! via [`ModelCallPlugin::with_excerpts`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use trogonai_harness_host_native::model_call_component::{ModelCallComponent, ModelCallLoadError};
use trogonai_harness_sdk::model_call::ModelCallPlugin;

/// Why loading a native model-call plugin component failed.
#[derive(Debug, thiserror::Error)]
pub enum ModelCallComponentError {
    /// The supplied component path was not absolute.
    #[error("model-call component path must be absolute: {}", .0.display())]
    PathNotAbsolute(PathBuf),
    /// The component failed validation, import checks, or compilation.
    #[error("{0}")]
    Load(#[from] ModelCallLoadError),
}

/// Explicit native entry points for `model-call-plugin` WebAssembly components.
pub struct LocalModelCall;

impl LocalModelCall {
    /// Loads and validates a `model-call-plugin` component from an explicit absolute path.
    ///
    /// # Errors
    ///
    /// Returns [`ModelCallComponentError`] when `path` is relative, unreadable,
    /// oversized, non-binary, imports forbidden interfaces, or fails to compile.
    pub fn load_component_file(path: impl AsRef<Path>) -> Result<ModelCallComponent, ModelCallComponentError> {
        let path = path.as_ref();
        if !path.is_absolute() {
            return Err(ModelCallComponentError::PathNotAbsolute(path.to_path_buf()));
        }
        ModelCallComponent::from_file(path).map_err(ModelCallComponentError::from)
    }

    /// Loads and validates a `model-call-plugin` component from explicit bytes.
    ///
    /// # Errors
    ///
    /// Returns [`ModelCallComponentError::Load`] when the bytes fail validation,
    /// import checks, or compilation.
    pub fn load_component_bytes(bytes: &[u8]) -> Result<ModelCallComponent, ModelCallComponentError> {
        ModelCallComponent::from_bytes(bytes).map_err(ModelCallComponentError::from)
    }

    /// Wraps `component` as a bounded [`ModelCallPlugin`] with excerpts withheld by default.
    #[must_use]
    pub fn plugin(component: ModelCallComponent) -> ModelCallPlugin {
        ModelCallPlugin::new(Arc::new(component))
    }
}
