use trogonai_harness_host::LeafName;
use trogonai_harness_types::Profile;

pub(super) const SESSIONS: LeafName = LeafName::from_static(Profile::SESSIONS_DIR);
pub(super) const MARKER: LeafName = LeafName::from_static("style-session.json");
