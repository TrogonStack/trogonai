//! Constants for the `definitions_selection` module.

use std::sync::OnceLock;

use trogonai_harness_config::PromptPolicy;

/// The variable that names the definition directory.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_DEFINITIONS";

pub(super) static SELECTED: OnceLock<Option<PromptPolicy>> = OnceLock::new();
