/// What the parent's block of deliveries opens with.
pub(super) const CONTEXT_OPEN: &str = "<subagent_deliveries trusted_runtime_context=\"true\">\n";

/// What it closes with.
pub(super) const CONTEXT_CLOSE: &str = "</subagent_deliveries>\n";

/// What each part inside it is introduced by.
pub(super) const LINE_PREFIX: &str = "- ";

/// The id a retention gap is reported under.
///
/// Not an id the record issued: a gap stands for deliveries that are gone, so
/// there is no delivery to name it after.
pub(super) const PARENT_RETENTION_GAP_ID: &str = "trogonai-retention-gap";
