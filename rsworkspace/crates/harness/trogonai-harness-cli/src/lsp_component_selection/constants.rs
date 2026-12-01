//! Constants for the `lsp_component_selection` module.

use super::LanguageHandle;
use std::sync::OnceLock;
use trogonai_harness_host_native::language_services::LspComponent;

/// The variable that selects the component.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_LSP_COMPONENT";

pub(super) static SELECTED: OnceLock<Option<LspComponent>> = OnceLock::new();

/// The process's one language session, opened by the first run that knows its
/// workspace roots. Every later interactive turn reuses it, so servers are not
/// restarted per turn; the entry shuts it down when the process ends.
pub(super) static SESSION: OnceLock<Option<LanguageHandle>> = OnceLock::new();
