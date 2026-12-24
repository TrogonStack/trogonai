//! Constants for the `definitions_selection` module.

use std::sync::OnceLock;

use trogonai_harness_config::PromptPolicy;

/// The variable that names the definition directory.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_DEFINITIONS";

/// The directory, under the definition directory, of per-family parts.
pub(super) const FAMILIES: &str = "families";

/// The directory, under the definition directory, of per-model parts.
pub(super) const MODELS: &str = "models";

pub(super) static SELECTED: OnceLock<Option<PromptPolicy>> = OnceLock::new();
