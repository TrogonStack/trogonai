//! Constants for the `contract_approver_selection` module.

use std::sync::OnceLock;
use trogonai_harness_host_native::EmbeddedComponent;
use trogonai_harness_host_native::contract_approver::ContractApproverComponent;

/// The variable that selects the component.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_CONTRACT_APPROVER_COMPONENT";

/// The approver this binary carries, when it was built with one.
#[cfg(trogonai_embedded_contract_approver)]
#[allow(
    unsafe_code,
    reason = "a release vouches for the precompiled code it embeds; see `embedded_component!`"
)]
pub(super) const EMBEDDED: Option<EmbeddedComponent<'static>> = Some(embedded_component!(
    "trogonai-contract-approver",
    include_bytes!(env!("TROGONAI_EMBEDDED_CONTRACT_APPROVER")),
    "trogonai-contract-approver"
));

/// The approver this binary carries, when it was built with one.
#[cfg(not(trogonai_embedded_contract_approver))]
pub(super) const EMBEDDED: Option<EmbeddedComponent<'static>> = None;

pub(super) static SELECTED: OnceLock<Option<ContractApproverComponent>> = OnceLock::new();

/// Whether the operator named the component, rather than the binary supplying its own.
pub(super) static NAMED: OnceLock<bool> = OnceLock::new();
