pub(super) const CONNECTOR_KEY: &str = "github";
pub(super) const EVENT_HEADER: &str = "X-GitHub-Event";
pub(super) const UNKNOWN_DELIVERY: &str = "unknown";
pub(super) const VERSION_CONTEXT_PREFIX: &str = "github.mirror.version.v1:";
pub(super) const STATE_LABEL: &str = "github.mirror.state";
pub(super) const DRAFT_LABEL: &str = "github.mirror.draft";
pub(super) const HEAD_LABEL: &str = "github.mirror.head";
pub(super) const RESERVED_LABEL_PREFIX: &str = "github.mirror.";
/// The most links one GitHub body keeps.
pub(super) const MAX_LINKS: usize = 10;
pub(super) const MAX_URL: usize = 4000;
/// The longest owner or repository name a release asset reference keeps.
pub(super) const MAX_REPOSITORY_PART: usize = 128;
