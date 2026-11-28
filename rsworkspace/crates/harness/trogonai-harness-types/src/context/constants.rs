/// The whitespace trimmed off a rule body and off every line of it.
///
/// This is four ASCII bytes, not Unicode whitespace.
pub const TRIM_CHARS: [char; 4] = [' ', '\t', '\r', '\n'];

/// How much of an omitted source is quoted back before it is hashed instead.
pub const OMISSION_SOURCE_PREFIX_BYTES: usize = 256;

/// How many omissions are recorded one by one before the rest become a summary.
pub const RETAINED_OMISSION_COUNT: usize = 32;

/// What the model is told about how project instructions rank against its own.
pub const PROJECT_INSTRUCTION_GUIDANCE: &str = concat!(
    "Direct user instructions take precedence over project instructions. ",
    "When project instructions conflict, follow the narrowest applicable project scope."
);
