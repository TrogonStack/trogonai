/// A provider operation that uses a key. The key-state matrix distinguishes
/// wrapping from unwrapping because a decrypt-only key may still open an
/// existing envelope (ADR#0023, ADR#0030).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyUsage {
    Wrap,
    Unwrap,
}
