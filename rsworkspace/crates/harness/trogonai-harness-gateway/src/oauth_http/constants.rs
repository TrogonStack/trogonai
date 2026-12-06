use std::time::Duration;

/// How long an OAuth request runs before nobody is waiting for it any more.
///
/// Used when the flow named no deadline of its own. Device authorization polls
/// on a schedule the issuer sets, so a request that hangs past this has already
/// missed the poll it belonged to.
pub const DEFAULT_OAUTH_DEADLINE: Duration = Duration::from_millis(15_000);

/// How much of an OAuth answer the runtime will read.
///
/// A token response is a few hundred bytes. Anything approaching this is either
/// not an OAuth endpoint or is trying to make the runtime hold a secret-sized buffer it
/// will never parse.
pub(super) const MAX_OAUTH_RESPONSE_BYTES: usize = 64 * 1024;

/// The form encoding every posting endpoint in the device flow expects.
pub(super) const FORM_CONTENT_TYPE: &str = "application/x-www-form-urlencoded";

/// The content type used by JSON OAuth endpoints.
pub(super) const JSON_CONTENT_TYPE: &str = "application/json";

/// What the flow is told when an issuer answered with more than the runtime will hold.
pub(super) const RESPONSE_TOO_LARGE: &str = "the issuer answered with more than trogonai will read";

/// What the flow is told when an issuer did not answer inside its window.
pub(super) const DEADLINE_PASSED: &str = "the issuer did not answer in time";
