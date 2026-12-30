//! Explicit native loading of `status-hook` WebAssembly components for SDK profiles.
//!
//! Loading a hook component here never reads ambient environment variables or
//! grants multiplexer access unless the caller passes an explicit
//! [`MultiplexerGrant`].

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::Tracer;
pub use trogonai_harness_host_native::{HookComponent, HookLoadError, MultiplexerGrant};
use trogonai_harness_sdk::hooks::{DuplicateHandlerNameError, HookRuntime, HookRuntimeView};

/// Why loading or registering a native lifecycle hook component failed.
#[derive(Debug)]
pub enum HookComponentError {
    /// The supplied component path was not absolute.
    PathNotAbsolute(PathBuf),
    /// The underlying component loader refused the component.
    Load(HookLoadError),
    /// Registering the component on a hook runtime conflicted with an existing handler name.
    DuplicateHandler(DuplicateHandlerNameError),
}

impl fmt::Display for HookComponentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PathNotAbsolute(path) => {
                write!(formatter, "hook component path must be absolute: {}", path.display())
            }
            Self::Load(error) => write!(formatter, "{error}"),
            Self::DuplicateHandler(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for HookComponentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::PathNotAbsolute(_) => None,
            Self::Load(error) => Some(error),
            Self::DuplicateHandler(error) => Some(error),
        }
    }
}

impl From<HookLoadError> for HookComponentError {
    fn from(error: HookLoadError) -> Self {
        Self::Load(error)
    }
}

impl From<DuplicateHandlerNameError> for HookComponentError {
    fn from(error: DuplicateHandlerNameError) -> Self {
        Self::DuplicateHandler(error)
    }
}

/// Explicit native entry points for `status-hook` WebAssembly components.
pub struct LocalHooks;

impl LocalHooks {
    /// Loads a `status-hook` WebAssembly component from an explicit absolute path.
    ///
    /// Pass `None` for `grant` to withhold multiplexer access.
    ///
    /// # Errors
    ///
    /// Returns [`HookComponentError`] when `path` is relative or the component
    /// cannot be read or started.
    pub fn load_status_hook_file(
        path: impl AsRef<Path>,
        grant: Option<MultiplexerGrant>,
    ) -> Result<HookComponent, HookComponentError> {
        let path = path.as_ref();
        if !path.is_absolute() {
            return Err(HookComponentError::PathNotAbsolute(path.to_path_buf()));
        }
        HookComponent::from_file(path, grant).map_err(HookComponentError::from)
    }

    /// Loads a `status-hook` WebAssembly component from explicit bytes.
    ///
    /// Pass `None` for `grant` to withhold multiplexer access.
    ///
    /// # Errors
    ///
    /// Returns [`HookComponentError::Load`] when the engine or worker thread
    /// cannot be started.
    pub fn load_status_hook_bytes(
        name: &str,
        bytes: Vec<u8>,
        grant: Option<MultiplexerGrant>,
    ) -> Result<HookComponent, HookComponentError> {
        HookComponent::from_bytes(name, bytes, grant).map_err(HookComponentError::from)
    }

    /// Registers `component` for the observer lifecycle events it supports and
    /// freezes the resulting [`HookRuntimeView`].
    ///
    /// # Errors
    ///
    /// Returns [`HookComponentError::DuplicateHandler`] if registration fails
    /// with a duplicate handler name.
    pub fn status_hook_view(component: &HookComponent) -> Result<HookRuntimeView, HookComponentError> {
        let mut runtime = HookRuntime::new(Arc::new(Tracer::disabled()));
        Self::register_status_hook(&mut runtime, component)?;
        Ok(runtime.freeze())
    }

    /// Registers `component` onto an existing [`HookRuntime`] for every observer
    /// event `status-hook` supports.
    ///
    /// # Errors
    ///
    /// Returns [`HookComponentError::DuplicateHandler`] when `runtime` already
    /// holds a handler under `component`'s name.
    pub fn register_status_hook(
        runtime: &mut HookRuntime,
        component: &HookComponent,
    ) -> Result<(), HookComponentError> {
        let component = Arc::new(component.clone());
        runtime.register_session_start(Arc::clone(&component))?;
        runtime.register_turn_start(Arc::clone(&component))?;
        runtime.register_attention_required(Arc::clone(&component))?;
        runtime.register_post_turn_end(Arc::clone(&component))?;
        runtime.register_session_end(component)?;
        Ok(())
    }
}
