//! `TROGONAI_AGENT_CONTRACT_APPROVER_COMPONENT`: which policy approves contracts
//! the model proposes when no person can be asked.
//!
//! The model may draft a contract but never approve it. With nobody at a
//! terminal, a contract-approver component decides; without one, a proposal
//! stays a proposal. The variable names a component built by
//! `mise run harness:component-contract-approver`, or a team's own policy; without it,
//! the binary uses the approver it was built with, when it was built with one.

mod constants;

use std::path::Path;
use std::sync::Arc;

#[cfg(trogonai_embedded_contract_approver)]
use constants::EMBEDDED;
#[cfg(not(trogonai_embedded_contract_approver))]
use constants::EMBEDDED;
use constants::{NAMED, SELECTED, VARIABLE};
use trogonai_harness_host::ContractApprover;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host_native::EmbeddedComponent;
use trogonai_harness_host_native::contract_approver::ContractApproverComponent;

/// Loads the component `environment` selects, or the embedded one.
///
/// # Errors
///
/// Returns the message to print when the variable is set but its component
/// cannot be loaded.
pub(crate) fn select(environment: &dyn Environment) -> Result<(), String> {
    let component = load_with(environment, EMBEDDED)?;
    let _ = SELECTED.set(component);
    let _ = NAMED.set(named(environment));
    Ok(())
}

fn named(environment: &dyn Environment) -> bool {
    environment.var(VARIABLE).is_some_and(|path| !path.trim().is_empty())
}

fn load_with(
    environment: &dyn Environment,
    embedded: Option<EmbeddedComponent<'static>>,
) -> Result<Option<ContractApproverComponent>, String> {
    if let Some(path) = environment.var(VARIABLE).filter(|path| !path.trim().is_empty()) {
        return ContractApproverComponent::from_file(Path::new(path.trim()))
            .map(Some)
            .map_err(|error| format!("{VARIABLE}: {error}"));
    }
    embedded
        .map(|component| {
            ContractApproverComponent::from_bytes(component)
                .map_err(|error| format!("the embedded contract approver: {error}"))
        })
        .transpose()
}

/// Whether the operator chose the approver for this run.
///
/// A policy the operator chose is one they expect the model's proposals to be put to; the
/// one a binary was built with is a default nobody picked for this workspace.
pub(crate) fn named_by_operator() -> bool {
    NAMED.get().copied().unwrap_or(false)
}

/// The approver component's policy, when one was selected.
pub(crate) fn approver() -> Option<Arc<dyn ContractApprover>> {
    SELECTED
        .get()
        .and_then(Option::as_ref)
        .map(ContractApproverComponent::approver)
}

#[cfg(test)]
mod tests;
