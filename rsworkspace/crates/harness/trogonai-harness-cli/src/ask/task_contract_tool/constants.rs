//! Constants for the `ask::task_contract_tool` module.

/// The tool's name, which a child session is never offered.
pub(crate) const TASK_CONTRACT_TOOL: &str = "task_contract";

pub(super) const DESCRIPTION: &str = "Define or tighten the task contract this run is held to: what 'done' means, as acceptance checks the harness runs itself when you finish. When to use: at the start of a task whose success can be checked by commands (tests, builds, linters), call `propose` with the goal, the checks and the files the checks read (`protect`), so your work is judged by them rather than by your own word; or, while a contract is active, `add_check` or `protect` to make it stricter. `view` shows the contract in force. A proposal holds the run only after a person or the approval policy accepts it; you cannot loosen an active contract.";
