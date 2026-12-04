pub(super) const TEXT_SERIALIZE_CANNOT_FAIL: &str = "serializing text as a JSON string cannot fail";

pub(super) const SERIALIZE_CANNOT_FAIL: &str = "serializing a parsed JSON value cannot fail";

pub(super) const WRITE_CANNOT_FAIL: &str = "writing into a String cannot fail";

pub(super) const MAX_TEMPLATE_EXPRESSIONS: usize = 64;

/// How much comparison work one catalog's worth of matching may cost.
pub const DEFAULT_TEMPLATE_MATCH_STEPS: usize = 1024 * 1024;
