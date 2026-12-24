/// The standard alphabet, in the order the encoding numbers it.
pub(super) const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The character that fills out a final quantum.
pub(super) const PAD: u8 = b'=';
