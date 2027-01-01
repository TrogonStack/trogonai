//! Typed task-contract and contract-checker capabilities for direct SDK profiles.
//!
//! Profiles run with no task contract and no contract checker by default.
//! Attaching a [`TaskContract`] requires an explicit [`ContractChecker`] or
//! [`ContractCheckerOpener`]; missing, unavailable, or failing checkers fail
//! closed before any model request is sent.

use std::rc::Rc;
use std::sync::Arc;

pub use trogonai_harness_acp::server::ContractCheckerOpener;
pub use trogonai_harness_host::{CheckerError, ContractChecker};
pub use trogonai_harness_types::contract::{
    AcceptanceCheck, AttemptBudget, Baseline, CheckOutcome, CheckReport, ContractError, ContractVerdict, PathChange,
    PathChangeKind, ProtectedPattern, TaskContract,
};
pub use trogonai_harness_types::{CheckId, ContractId};

/// Wraps a fixed [`ContractChecker`] instance as a [`ContractCheckerOpener`].
#[must_use]
pub fn fixed_contract_checker(checker: Arc<dyn ContractChecker>) -> ContractCheckerOpener {
    Rc::new(move |_workspace_root| Some(Arc::clone(&checker)))
}
