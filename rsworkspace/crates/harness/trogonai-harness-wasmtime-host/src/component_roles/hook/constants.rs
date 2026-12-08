//! Constants for the `hook` module.

/// Every import a hook world may declare: `pure-hook` uses the first,
/// `status-hook` both.
pub(in crate::component_roles) const HOOK_IMPORTS: &[&str] = &[
    "trogonstack:trogonai-hook/types@0.3.0",
    "trogonstack:trogonai-hook/multiplexer@0.3.0",
];

/// The one interface every hook world exports.
pub(in crate::component_roles) const HOOK_EXPORT: &str = "trogonstack:trogonai-hook/hook@0.3.0";

/// How many distinct events a hook world defines, and so the most a
/// registration may advertise.
pub(super) const HOOK_EVENTS: usize = trogonai_harness_contracts::hook::HookKind::ALL.len();
