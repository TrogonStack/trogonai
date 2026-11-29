//! Identifiers and limits for the native tool roles.

use std::time::Duration;

pub(crate) const WORKSPACE_ID: &str = "workspace-0";

/// The id an approved external read target is lent under for one call.
pub(crate) const EXTERNAL_TARGET_ID: &str = "external-0";

pub(crate) const DESCRIBE_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) const MAX_DEFINITION_TEXT_BYTES: usize = 64 * 1024;
