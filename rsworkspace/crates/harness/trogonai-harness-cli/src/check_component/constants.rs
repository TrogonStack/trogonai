//! Constants for the `check_component` module.

use std::sync::{Arc, OnceLock};

use trogonai_harness_tool_roles::CompiledToolRoles;

/// The component's file name, as `mise run harness:components` builds it.
pub const CHECK_COMPONENT: &str = crate::constants::CHECK_TOOL_COMPONENT;

/// The variable that names a directory of components to serve instead.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_TOOL_COMPONENTS";

/// The copy this binary carries, when it was built with one.
#[cfg(trogonai_embedded_check_tool)]
pub(super) const EMBEDDED: Option<&[u8]> = Some(include_bytes!(env!("TROGONAI_EMBEDDED_CHECK_TOOL")));

/// The copy this binary carries, when it was built with one.
#[cfg(not(trogonai_embedded_check_tool))]
pub(super) const EMBEDDED: Option<&[u8]> = None;

/// The compiled component, once a session first declares a check.
pub(super) static COMPILED: OnceLock<Result<Arc<CompiledToolRoles>, String>> = OnceLock::new();
