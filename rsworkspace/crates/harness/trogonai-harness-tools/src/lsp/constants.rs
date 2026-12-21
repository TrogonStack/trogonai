/// The most diagnostics listed for one file.
pub const MAX_PER_FILE: usize = 10;

/// The most diagnostics listed in one report.
pub const MAX_PER_REPORT: usize = 30;

/// The most bytes one report takes.
pub const MAX_REPORT_BYTES: usize = 4 * 1024;

/// The most locations listed for a definition or references.
pub const MAX_LOCATIONS: usize = 50;

/// The most symbols listed.
pub const MAX_SYMBOLS: usize = 20;

/// The most bytes of hover text shown.
pub const MAX_HOVER_BYTES: usize = 2 * 1024;

/// The most locations or symbols a program is given in one answer. A program
/// filters what it is given, so it is given more than the model would be.
pub const MAX_JSON_ITEMS: usize = 200;

/// The most bytes of a source line shown beside a location.
pub const MAX_LINE_BYTES: usize = 200;

pub(super) const DESCRIPTION: &str = "Ask the configured language server about code. Operations: diagnostics (path) returns the errors it reports for a file right now; definition, references and hover (path, line, symbol) find where the symbol named on that one-based line is defined, everywhere it is used, or what it is (pass occurrence when the name appears more than once on the line); document_symbols (path) lists what a file declares; workspace_symbols (query) searches declarations by name across the workspace, using servers already running for files asked about earlier. Edits made with write_file or edit_file are already checked for new errors after each step.";

/// The operations, as the schema lists them.
pub(super) const OPERATIONS: [&str; 6] = [
    "diagnostics",
    "definition",
    "references",
    "hover",
    "document_symbols",
    "workspace_symbols",
];
