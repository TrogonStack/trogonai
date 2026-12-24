//! Constants for the `check_component` module.

use std::sync::{Arc, OnceLock};

use trogonai_harness_tool_roles::{CompiledToolRoles, EmbeddedComponent};

/// The component's file name, as `mise run harness:components` builds it.
pub const CHECK_COMPONENT: &str = crate::constants::CHECK_TOOL_COMPONENT;

/// The variable that names a directory of components to serve instead.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_TOOL_COMPONENTS";

/// The copy this binary carries, when it was built with one.
#[cfg(trogonai_embedded_check_tool)]
#[allow(
    unsafe_code,
    reason = "a release vouches for the precompiled code it embeds; see `embedded_component!`"
)]
pub(super) const EMBEDDED: Option<EmbeddedComponent<'static>> = Some(embedded_component!(
    CHECK_COMPONENT,
    include_bytes!(env!("TROGONAI_EMBEDDED_CHECK_TOOL")),
    "trogonai-check-tool"
));

/// The copy this binary carries, when it was built with one.
#[cfg(not(trogonai_embedded_check_tool))]
pub(super) const EMBEDDED: Option<EmbeddedComponent<'static>> = None;

/// The compiled component, once a session first declares a check.
pub(super) static COMPILED: OnceLock<Result<Arc<CompiledToolRoles>, String>> = OnceLock::new();
