use std::time::Duration;

/// How many redirects one fetch follows before giving up.
pub(super) const MAX_REDIRECT_HOPS: usize = 10;

/// How long a single hop gets when the caller named no deadline of its own.
pub(super) const DEFAULT_HOP_TIMEOUT: Duration = Duration::from_secs(60);

/// What a refusal names when the response carried more than one encoding field.
///
/// The fields are not concatenated: which of them applied is exactly what is
/// unknown, so what the model is told is that there was more than one.
pub(super) const MULTIPLE_ENCODINGS: &[u8] = b"multiple Content-Encoding fields";
