use crate::provider_catalog::PROVIDERS;

/// The most provider slugs the picker column can hold.
pub const MAX_PROVIDER_OPTIONS: usize = PROVIDERS.len();

/// The API key column shows a cursor bar before the masked field.
pub const KEY_FIELD_PREFIX: &str = "\u{2503} ";

/// What the API key column shows while the field is empty.
pub const KEY_FIELD_PLACEHOLDER: &str = "Paste or type a key";

pub(super) const KEY_FIELD_BULLET: &str = "\u{2022}";

/// How many masking glyphs a key field shows at most.
pub const MAX_KEY_MASK_GLYPHS: usize = 32;

/// The most teams the team column lists.
pub const MAX_TEAM_OPTIONS: usize = 128;

/// The widest column the picker renders.
pub const MAX_COLUMN_OPTIONS: usize = 128;

/// The longest rendered API key field, prefix and masking included.
pub const MAX_KEY_FIELD_BYTES: usize = KEY_FIELD_PREFIX.len() + 96;
