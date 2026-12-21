/// The longest a model name may be in a settings file.
pub const MAX_MODEL_BYTES: usize = 1024;

/// The blanks a stored model name may not be padded with.
pub(crate) const MODEL_PADDING: [char; 4] = [' ', '\t', '\r', '\n'];
