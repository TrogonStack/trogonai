use std::time::Duration;

/// Where a command is posted.
pub const ENDPOINT: &str = "https://api.vercel.com/v1/sandboxes/cmd";

/// How long the socket is given to answer before it is given up on.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// The most of a reply that is read before the rest is thrown away.
///
/// A sandbox answers with one small JSON object. Anything past this is not that
/// object, and reading it would be reading whatever a wrong endpoint returned.
pub const REPLY_LIMIT: usize = 1 << 20;
