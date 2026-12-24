pub(super) const HEADER_BYTES: usize = 88;
pub(super) const COMPUTE: u8 = 2;
pub(super) const RAW_MAGIC: &[u8; 4] = b"BC\xc0\xde";
pub(super) const WRAPPER_MAGIC: &[u8; 4] = b"\xde\xc0\x17\x0b";
