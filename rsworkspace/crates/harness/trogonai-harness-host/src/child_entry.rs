//! What a name inside an open directory is, without following a link.

use trogonai_harness_types::FileKind;

/// One name directly inside a directory, and what that name is.
///
/// The kind is what the name itself is, with nothing followed: a link to a
/// directory is a link here. A walk that has to stay inside an area it is
/// allowed to touch cannot be told that a link is a directory, because by the
/// time it acted on that answer the question of where the link led would already
/// have been settled for it.
///
/// Unordered as a value, because there is no order between a file and a link
/// that means anything. A caller that shows a listing sorts it by name, which is
/// the order a person reading a directory expects and the order two runs agree
/// on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildEntry {
    /// The name, with no directory part.
    pub name: String,
    /// What the name is, with no link followed.
    pub kind: FileKind,
}
