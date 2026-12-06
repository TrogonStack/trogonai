/// Why a `write!` into a `String` is unwrapped rather than propagated: the only
/// error a `String` sink can report is one it never produces.
pub(crate) const WRITE_CANNOT_FAIL: &str = "writing into a String cannot fail";
