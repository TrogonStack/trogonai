//! The `application/x-www-form-urlencoded` body every OAuth post carries.

use crate::secret::SecretBytes;

/// A form body, built one field at a time.
pub(crate) struct FormBody(SecretBytes);

impl FormBody {
    /// An empty body.
    pub(crate) const fn new() -> Self {
        Self(SecretBytes::empty())
    }

    /// Appends one field, encoding both halves.
    pub(crate) fn field(&mut self, key: &str, value: &str) -> &mut Self {
        if !self.0.is_empty() {
            self.0.push(b'&');
        }
        percent_encode(&mut self.0, key);
        self.0.push(b'=');
        percent_encode(&mut self.0, value);
        self
    }

    /// The body as text, for the transport to send.
    pub(crate) fn as_text(&self) -> &str {
        self.0.expose_text()
    }
}

/// Percent-encodes everything outside the unreserved set of RFC 3986.
///
/// Unreserved is `A-Za-z0-9`, `-`, `_`, `.` and `~`. Everything else is escaped,
/// including the space, which is why a client id with a space in it arrives as
/// `client%20id` rather than as two fields.
fn percent_encode(out: &mut SecretBytes, value: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte);
        } else {
            out.push(b'%');
            out.push(HEX[usize::from(byte >> 4)]);
            out.push(HEX[usize::from(byte & 0x0f)]);
        }
    }
}

#[cfg(test)]
mod tests;
