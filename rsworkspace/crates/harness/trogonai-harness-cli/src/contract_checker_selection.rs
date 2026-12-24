//! `TROGONAI_AGENT_CONTRACT_CHECKER_COMPONENT`: which contract-checker component
//! judges task contracts.
//!
//! A run held to a contract (`ask --contract`) needs a checker, and the checker
//! is always a WebAssembly component: the agent never runs acceptance checks
//! itself. The variable names one built by `mise run harness:component-contract-checker`
//! or a team's own; without it, the binary uses the checker it was built with,
//! when it was built with one. The variable is read once, beside the entry's
//! other selections, so a path that does not load fails the launch with a
//! message instead of failing the first contract.

mod constants;

use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(trogonai_embedded_contract_checker)]
use constants::EMBEDDED;
#[cfg(not(trogonai_embedded_contract_checker))]
use constants::EMBEDDED;
pub(crate) use constants::NO_CHECKER;
use constants::{CREDENTIAL_FRAGMENTS, PASS_ENV_VARIABLE, SELECTED, VARIABLE};
use trogonai_harness_host::ContractChecker;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host_native::EmbeddedComponent;
use trogonai_harness_host_native::contract_checker::ContractCheckerComponent;

/// Loads the component `environment` selects, or the embedded one.
///
/// # Errors
///
/// Returns the message to print when the variable is set but its component
/// cannot be loaded.
pub(crate) fn select(environment: &dyn Environment) -> Result<(), String> {
    let pass_env = pass_env(environment)?;
    let component = load_with(environment, EMBEDDED)?.map(|component| component.with_pass_env(pass_env));
    let _ = SELECTED.set(component);
    Ok(())
}

/// The names [`PASS_ENV_VARIABLE`] lists, in order and without repeats.
///
/// # Errors
///
/// Returns the message to print for a name that is not a variable name or
/// that looks like a credential.
fn pass_env(environment: &dyn Environment) -> Result<Vec<String>, String> {
    let Some(list) = environment.var(PASS_ENV_VARIABLE) else {
        return Ok(Vec::new());
    };
    let mut names: Vec<String> = Vec::new();
    for name in list.split(',').map(str::trim).filter(|name| !name.is_empty()) {
        let mut characters = name.chars();
        let well_formed = characters
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && characters.all(|rest| rest.is_ascii_alphanumeric() || rest == '_');
        if !well_formed {
            return Err(format!("{PASS_ENV_VARIABLE}: `{name}` is not a variable name"));
        }
        let upper = name.to_ascii_uppercase();
        if let Some(fragment) = CREDENTIAL_FRAGMENTS.iter().find(|fragment| upper.contains(**fragment)) {
            return Err(format!(
                "{PASS_ENV_VARIABLE}: `{name}` looks like a credential ({fragment}); a check's \
                 output is shown to the model, so it cannot be passed to one"
            ));
        }
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

/// [`select`]'s choice, with the embedded component given rather than compiled in.
fn load_with(
    environment: &dyn Environment,
    embedded: Option<EmbeddedComponent<'static>>,
) -> Result<Option<ContractCheckerComponent>, String> {
    if let Some(path) = environment.var(VARIABLE).filter(|path| !path.trim().is_empty()) {
        return ContractCheckerComponent::from_file(Path::new(path.trim()))
            .map(Some)
            .map_err(|error| format!("{VARIABLE}: {error}"));
    }
    embedded
        .map(|component| {
            ContractCheckerComponent::from_bytes(component)
                .map_err(|error| format!("the embedded contract checker: {error}"))
        })
        .transpose()
}

/// Whether a component was selected, so a contract can be judged at all.
pub(crate) fn available() -> bool {
    SELECTED.get().is_some_and(Option::is_some)
}

/// A checker for the workspace at `root`, when a component was selected.
pub(crate) fn checker(root: PathBuf) -> Option<Arc<dyn ContractChecker>> {
    SELECTED
        .get()
        .and_then(Option::as_ref)
        .map(|component| component.checker(root))
}

#[cfg(test)]
mod tests;
