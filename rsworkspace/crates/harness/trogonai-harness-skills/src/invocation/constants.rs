/// What the model is told when discovery came back incomplete.
///
/// A marker rather than the person's notice: the model is being told that its
/// catalog is short, not being handed a path to go fix.
pub const DISCOVERY_MODEL_NOTICE: &str = "<skill_discovery_warning details=\"context_notice\" />\n";
