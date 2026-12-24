//! Constants for the `hook_component_selection` module.

use std::sync::OnceLock;
use trogonai_harness_host_native::EmbeddedComponent;
use trogonai_harness_host_native::HookComponent;

/// The variable that selects the component.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_HOOK_COMPONENT";

pub(super) static SELECTED: OnceLock<Option<HookComponent>> = OnceLock::new();

/// The Herdr hook this binary carries, when it was built with one.
#[cfg(trogonai_embedded_herdr_hook)]
#[allow(
    unsafe_code,
    reason = "a release vouches for the precompiled code it embeds; see `embedded_component!`"
)]
pub(super) const EMBEDDED: Option<EmbeddedComponent<'static>> = Some(embedded_component!(
    "trogonai-herdr-hook",
    include_bytes!(env!("TROGONAI_EMBEDDED_HERDR_HOOK")),
    "trogonai-herdr-hook"
));

/// The Herdr hook this binary carries, when it was built with one.
#[cfg(not(trogonai_embedded_herdr_hook))]
pub(super) const EMBEDDED: Option<EmbeddedComponent<'static>> = None;

/// The name the embedded hook is registered under.
pub(super) const EMBEDDED_NAME: &str = "trogonai-herdr-hook";
