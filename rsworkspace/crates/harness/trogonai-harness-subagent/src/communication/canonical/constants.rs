/// The envelope base64-encoded text is stored inside.
///
/// `{"encoding":"base64","data":""}`, whose length is the fixed part of what one
/// piece of encoded text costs.
pub(super) const BASE64_ENVELOPE_BYTES: usize = 31;
