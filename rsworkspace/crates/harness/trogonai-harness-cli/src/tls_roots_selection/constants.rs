//! Constants for the `tls_roots_selection` module.

use super::Selected;
use std::sync::OnceLock;

/// The trogonai-specific variable, read first.
pub(crate) const VARIABLE: &str = "TROGONAI_AGENT_EXTRA_CA_FILE";

/// The conventional variable, read when [`VARIABLE`] is unset.
pub(crate) const FALLBACK_VARIABLE: &str = "SSL_CERT_FILE";

pub(super) static SELECTED: OnceLock<Option<Selected>> = OnceLock::new();
