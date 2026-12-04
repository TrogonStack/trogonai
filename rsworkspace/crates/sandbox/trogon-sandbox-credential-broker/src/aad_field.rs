/// Appends `field` to additional authenticated data with a big-endian length prefix, so the boundaries between
/// fields cannot be shifted.
pub(crate) fn push_field(out: &mut Vec<u8>, field: &[u8]) {
    out.extend_from_slice(&(field.len() as u32).to_be_bytes());
    out.extend_from_slice(field);
}
