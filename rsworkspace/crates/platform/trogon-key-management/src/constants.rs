/// Upper bound on JWS signing input. A grant's header and claims are a few
/// hundred bytes; this leaves room without letting a caller hash a document.
pub const MAX_SIGNING_INPUT_BYTES: usize = 16 * 1024;
