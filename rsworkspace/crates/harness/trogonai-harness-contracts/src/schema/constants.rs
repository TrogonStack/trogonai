/// The most description text a provider is sent for one tool or one argument.
pub const DESCRIPTION_MAX_BYTES: usize = 1024;

/// What replaces the tail of a description that did not fit.
pub const TRUNCATION_MARKER: &str = "... [truncated]";

/// The keywords whose value is a map from a name to a schema, so that a key
/// in it is a name somebody chose and not a keyword.
pub(super) const NAMED_SCHEMAS: [&str; 5] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];

/// The keywords whose value is data a schema carries rather than more schema.
///
/// A default or an example may well be an object with a `description` of its
/// own. That is a value the tool was written to accept, and cutting it would
/// change what the schema says is valid.
pub(super) const CARRIED_VALUES: [&str; 4] = ["default", "const", "enum", "examples"];
