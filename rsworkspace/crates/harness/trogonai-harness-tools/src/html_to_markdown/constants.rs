/// As much markdown as a page can produce when the caller sets no ceiling.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 10 * 1024 * 1024;

/// The longest tag name that is compared against; anything longer is truncated.
pub(super) const MAX_TAG_NAME_BYTES: usize = 32;

/// How far past an `&` a semicolon may sit and still close an entity.
pub(super) const MAX_ENTITY_SCAN_BYTES: usize = 32;

/// Room for the entities an attribute value can grow into while being decoded.
pub(super) const ATTRIBUTE_DECODE_SLACK: usize = 16;

pub(super) const TAG_NAMES_ARE_ASCII: &str = "a tag name is ASCII alphanumeric by construction";
