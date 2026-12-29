//! Constants for the `hook_component_selection` module.

use std::sync::OnceLock;
use std::time::Duration;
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

/// The variable that names the hook component of a `hosted-acp` launch.
pub const HOSTED_VARIABLE: &str = "TROGONAI_HOSTED_HOOK_COMPONENT";

/// The name the hosted bridge is registered under.
pub(super) const HOSTED_HANDLER_NAME: &str = "hosted.component";

/// How long one hosted hook call may take. A cancelled turn waits no longer than this for it.
pub(super) const HOSTED_CALL_DEADLINE: Duration = Duration::from_secs(2);

/// What the model is told when a hook tries to change a call.
pub(super) const HOSTED_REWRITE_REFUSED: &str =
    "A lifecycle hook tried to change this call. The call did not run, because hosted hooks may only allow or block.";
