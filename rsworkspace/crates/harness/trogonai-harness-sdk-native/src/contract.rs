//! Explicit native loading of `contract-checker` WebAssembly components for SDK profiles.
//!
//! Loaded components pass no extra environment variables by default and bind
//! each checker instance to the session's canonical workspace root.

use std::path::{Path, PathBuf};
use std::rc::Rc;

pub use trogonai_harness_host_native::contract_checker::{ContractCheckerComponent, ContractCheckerLoadError};
use trogonai_harness_sdk::contract::ContractCheckerOpener;

/// Why loading a native contract-checker component failed.
#[derive(Debug, thiserror::Error)]
pub enum ContractCheckerComponentError {
    /// The supplied component path was not absolute.
    #[error("contract-checker component path must be absolute: {}", .0.display())]
    PathNotAbsolute(PathBuf),
    /// The component could not be read or its engine could not be prepared.
    #[error("{0}")]
    Load(#[from] ContractCheckerLoadError),
}

/// Explicit native entry points for `contract-checker` WebAssembly components.
pub struct LocalContractChecker;

impl LocalContractChecker {
    /// Loads a `contract-checker` component from an explicit absolute path.
    ///
    /// # Errors
    ///
    /// Returns [`ContractCheckerComponentError`] when `path` is relative,
    /// unreadable, or the Wasmtime engine cannot be configured.
    pub fn load_component_file(
        path: impl AsRef<Path>,
    ) -> Result<ContractCheckerComponent, ContractCheckerComponentError> {
        let path = path.as_ref();
        if !path.is_absolute() {
            return Err(ContractCheckerComponentError::PathNotAbsolute(path.to_path_buf()));
        }
        ContractCheckerComponent::from_file(path).map_err(ContractCheckerComponentError::from)
    }

    /// Loads a `contract-checker` component from explicit bytes.
    ///
    /// # Errors
    ///
    /// Returns [`ContractCheckerComponentError::Load`] when the engine cannot
    /// be configured.
    pub fn load_component_bytes(bytes: Vec<u8>) -> Result<ContractCheckerComponent, ContractCheckerComponentError> {
        ContractCheckerComponent::from_bytes(bytes).map_err(ContractCheckerComponentError::from)
    }

    /// Produces a workspace-scoped [`ContractCheckerOpener`] for `component`.
    #[must_use]
    pub fn opener(component: ContractCheckerComponent) -> ContractCheckerOpener {
        Rc::new(move |workspace_root| Some(component.checker(workspace_root)))
    }
}
