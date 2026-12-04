use std::time::Duration;

pub const DEFAULT_API_URL: &str = "https://api.e2b.app";
pub const DEFAULT_DOMAIN: &str = "e2b.app";

pub(crate) const MAX_TIMEOUT_SECS: u32 = 86_400;

/// How long a connection may take to establish.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Header the API key travels in.
pub(crate) const API_KEY_HEADER: &str = "X-API-Key";

/// Longest sandbox id accepted into a request path.
pub(crate) const MAX_ID_BYTES: usize = 128;

/// Longest provider message kept from an error body, in characters.
pub(crate) const MAX_ERROR_MESSAGE_CHARS: usize = 300;

/// Largest snapshot create reply accepted.
pub(crate) const MAX_CREATE_SNAPSHOT_REPLY_BYTES: usize = 16 * 1024;

/// Largest template reply accepted when resolving a snapshot.
pub(crate) const MAX_RESOLVE_SNAPSHOT_REPLY_BYTES: usize = 128 * 1024;

/// Suffix of the identity E2B returns for an unnamed snapshot.
pub(crate) const UNNAMED_SNAPSHOT_SUFFIX: &str = ":default";

/// Build status of a template whose snapshot can be restored.
pub(crate) const READY_BUILD_STATUS: &str = "ready";

/// HTTP status reported for an id that cannot be placed in a request path.
pub(crate) const INVALID_ID_STATUS: u16 = 400;

/// Sandbox states a metadata lookup covers. A pausing sandbox is listed as paused.
pub(crate) const LISTED_STATES: &str = "running,paused";

/// How many sandboxes one list page asks for: the most E2B hands out per page.
pub(crate) const LIST_PAGE_LIMIT: u32 = 100;

/// How many pages a metadata lookup follows before it gives up. One attempt matches only a few sandboxes, so the cap
/// exists only so a cursor that never ends cannot loop forever.
pub(crate) const MAX_LIST_PAGES: usize = 10;

/// Response header that carries the cursor of the next list page.
pub(crate) const NEXT_TOKEN_HEADER: &str = "x-next-token";
