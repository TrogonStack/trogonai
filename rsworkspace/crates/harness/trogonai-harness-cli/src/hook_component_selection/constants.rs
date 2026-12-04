//! Constants for the `hook_component_selection` module.

use std::sync::OnceLock;
use trogonai_harness_host_native::HookComponent;

/// The variable that selects the component.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_HOOK_COMPONENT";

pub(super) static SELECTED: OnceLock<Option<HookComponent>> = OnceLock::new();

/// The Herdr hook this binary carries, when it was built with one.
#[cfg(trogonai_embedded_herdr_hook)]
pub(super) const EMBEDDED: Option<&[u8]> = Some(include_bytes!(env!("TROGONAI_EMBEDDED_HERDR_HOOK")));

/// The Herdr hook this binary carries, when it was built with one.
#[cfg(not(trogonai_embedded_herdr_hook))]
pub(super) const EMBEDDED: Option<&[u8]> = None;

/// The name the embedded hook is registered under.
pub(super) const EMBEDDED_NAME: &str = "trogonai-herdr-hook";
