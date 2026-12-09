//! Entry names the runtime spells or builds itself, as the host takes them.
//!
//! The host takes a [`LeafName`], which is checked when it is made. The names
//! made here pass that check by construction, so a failure would be a bug in
//! this crate rather than something a caller could hand in.

use trogonai_harness_host::private_state::LeafName;
use trogonai_harness_types::ContentHash;

use crate::event_log::EventIdentifier;
use crate::log_markers::watermark_name;
use trogonai_harness_types::id::SessionId;

/// A name this crate spells in its own constants.
#[expect(
    clippy::expect_used,
    reason = "every name this crate spells in its constants is one plain entry: not empty, not `.` or `..`, and holding no separator"
)]
pub(crate) fn fixed_leaf(name: &'static str) -> LeafName {
    LeafName::new(name).expect("a name this crate spells itself is a leaf name")
}

/// The entry a session's directory sits under.
#[expect(
    clippy::expect_used,
    reason = "a SessionId holds only letters, digits, `.`, `_` and `-`, and is never `.` or `..`, so it is always a leaf name"
)]
pub(crate) fn session_dir_leaf(id: &SessionId) -> LeafName {
    LeafName::new(id.as_str()).expect("a session id is a leaf name")
}

/// The entry named by a content hash in hex, with `suffix` after it.
#[expect(
    clippy::expect_used,
    reason = "hex digits followed by a suffix this crate spells without a separator are always a leaf name"
)]
pub(crate) fn digest_leaf(digest: &ContentHash, suffix: &'static str) -> LeafName {
    LeafName::new(format!("{digest}{suffix}")).expect("a hex digest names an entry")
}

/// The entry holding the commit watermark of one run of a log.
#[expect(
    clippy::expect_used,
    reason = "`commit.`, the generation in hex digits, and `.json` together are always a leaf name"
)]
pub(crate) fn watermark_leaf(generation: EventIdentifier) -> LeafName {
    LeafName::new(watermark_name(generation)).expect("a watermark name is a leaf name")
}
