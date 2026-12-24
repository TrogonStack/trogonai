//! Constants for the `contract_checker_selection` module.

use std::sync::OnceLock;
use trogonai_harness_host_native::EmbeddedComponent;
use trogonai_harness_host_native::contract_checker::ContractCheckerComponent;

/// The variable that selects the component.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_CONTRACT_CHECKER_COMPONENT";

/// The variable naming what else a check may see from this process.
///
/// Checks start with a fixed baseline (`PATH`, `HOME`, locale and the like),
/// so a toolchain located through its own variable (`RUSTUP_HOME`,
/// `JAVA_HOME`, `VIRTUAL_ENV`) needs naming here. It is the launching person's
/// choice, never a contract's: the model can write a contract, and a check's
/// output is shown to the model.
pub(super) const PASS_ENV_VARIABLE: &str = "TROGONAI_AGENT_CONTRACT_PASS_ENV";

/// Fragments of a name that marks a credential. A check's report reaches the
/// model and its provider, so no such variable is handed to one.
pub(super) const CREDENTIAL_FRAGMENTS: &[&str] = &["KEY", "SECRET", "TOKEN", "PASSWORD", "CREDENTIAL", "AUTH"];

/// The checker this binary carries, when it was built with one.
#[cfg(trogonai_embedded_contract_checker)]
#[allow(
    unsafe_code,
    reason = "a release vouches for the precompiled code it embeds; see `embedded_component!`"
)]
pub(super) const EMBEDDED: Option<EmbeddedComponent<'static>> = Some(embedded_component!(
    "trogonai-contract-checker",
    include_bytes!(env!("TROGONAI_EMBEDDED_CONTRACT_CHECKER")),
    "trogonai-contract-checker"
));

/// The checker this binary carries, when it was built with one.
#[cfg(not(trogonai_embedded_contract_checker))]
pub(super) const EMBEDDED: Option<EmbeddedComponent<'static>> = None;

pub(super) static SELECTED: OnceLock<Option<ContractCheckerComponent>> = OnceLock::new();

/// Why a contract could not be given a checker.
pub(crate) const NO_CHECKER: &str = "--contract needs a contract-checker component: set \
     TROGONAI_AGENT_CONTRACT_CHECKER_COMPONENT to one built by `mise run \
     component-contract-checker`";
