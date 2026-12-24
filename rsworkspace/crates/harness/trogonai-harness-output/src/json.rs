//! JSON text for the plain documents this crate renders.

use serde::Serialize;

/// The JSON text of a document built from strings, numbers, flags and lists.
///
/// Such documents have no maps with non-string keys and no fallible
/// `Serialize` impls, so serializing them into a `String` cannot fail.
#[expect(
    clippy::expect_used,
    reason = "serializing strings, numbers and flags into a string cannot fail"
)]
pub(crate) fn to_json<T: Serialize + ?Sized>(document: &T) -> String {
    serde_json::to_string(document).expect("a plain document is always serializable")
}
