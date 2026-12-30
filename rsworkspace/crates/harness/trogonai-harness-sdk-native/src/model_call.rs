//! Explicit native loading of `model-call-plugin` WebAssembly components for SDK profiles.
//!
//! Loaded components import only `trogonstack:trogonai-model-call/types@0.1.0`
//! and run in fresh fuel- and memory-bounded instances. [`LocalModelCall::plugin`]
//! withholds conversation excerpts by default; callers must opt in explicitly
//! via [`ModelCallPlugin::with_excerpts`].

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use trogonai_harness_host_native::model_call_component::{ModelCallComponent, ModelCallLoadError};
use trogonai_harness_sdk::model_call::ModelCallPlugin;

/// Why loading a native model-call plugin component failed.
#[derive(Debug)]
pub enum ModelCallComponentError {
    /// The supplied component path was not absolute.
    PathNotAbsolute(PathBuf),
    /// The component failed validation, import checks, or compilation.
    Load(ModelCallLoadError),
}

impl fmt::Display for ModelCallComponentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PathNotAbsolute(path) => {
                write!(
                    formatter,
                    "model-call component path must be absolute: {}",
                    path.display()
                )
            }
            Self::Load(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for ModelCallComponentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::PathNotAbsolute(_) => None,
            Self::Load(error) => Some(error),
        }
    }
}

impl From<ModelCallLoadError> for ModelCallComponentError {
    fn from(error: ModelCallLoadError) -> Self {
        Self::Load(error)
    }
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
