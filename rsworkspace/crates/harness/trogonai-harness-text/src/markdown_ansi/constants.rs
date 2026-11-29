/// Opens bold.
pub const BOLD_OPEN: &str = "\x1b[1m";

/// Closes bold. Also closes dim, which is the same terminal attribute.
pub const BOLD_CLOSE: &str = "\x1b[22m";

/// Opens italic.
pub const ITALIC_OPEN: &str = "\x1b[3m";

/// Closes italic.
pub const ITALIC_CLOSE: &str = "\x1b[23m";

/// Opens dim.
pub const DIM_OPEN: &str = "\x1b[2m";

/// Closes dim. Also closes bold, which is the same terminal attribute.
pub const DIM_CLOSE: &str = "\x1b[22m";

/// Opens underline.
pub const UNDERLINE_OPEN: &str = "\x1b[4m";

/// Closes underline.
pub const UNDERLINE_CLOSE: &str = "\x1b[24m";

/// Opens strikethrough.
pub const STRIKE_OPEN: &str = "\x1b[9m";

/// Closes strikethrough.
pub const STRIKE_CLOSE: &str = "\x1b[29m";

/// Separates two table cells on a row.
///
/// Padded on both sides so the separator lines up with the junction in
/// [`TABLE_JUNCTION`], which carries the same padding as box drawing.
pub const TABLE_COLUMN_SEP: &str = " \u{2502} ";

/// One cell of a table's horizontal rule.
pub const TABLE_HORIZ: &str = "\u{2500}";

/// Where a table's horizontal rule crosses a column separator.
pub const TABLE_JUNCTION: &str = "\u{2500}\u{253c}\u{2500}";

/// Opens each line of a blockquote.
pub const VERTICAL_RULE_PREFIX: &str = "\u{2502} ";

/// Opens each item of an unordered list.
pub const BULLET_MARKER: &str = "\u{2022} ";

/// Stands in for an unchecked task item's checkbox.
pub const TASK_PENDING_MARKER: &str = "\u{2610}";

/// Stands in for a checked task item's checkbox.
pub const TASK_COMPLETED_MARKER: &str = "\u{2713}";

/// How much of a possible table the renderer will hold before giving up on it
/// and emitting the lines as they came.
pub const MAX_PIPE_BUFFER_BYTES: usize = 32 * 1024;

/// How many cells wide a thematic break is drawn.
pub const HORIZONTAL_RULE_WIDTH: usize = 60;

/// OSC 8 links longer than this fall back to literal rendering.
pub const MAX_LINK_URL_BYTES: usize = 2083;
