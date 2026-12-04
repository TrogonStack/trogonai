/// How long a successful load keeps a later `.if_needed` request-path reload
/// from touching the secret store again.
pub(super) const REQUEST_PATH_VERIFIED_WINDOW_MS: u32 = 30_000;

pub(super) const SOURCE_NONE: u8 = u8::MAX;
