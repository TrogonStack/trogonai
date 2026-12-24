/// How much of an error body is read before the runtime stops caring what it says.
pub(super) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// How much of a model catalog the runtime will read.
pub(super) const MAX_CATALOG_BYTES: usize = 16 * 1024 * 1024;

/// How much of a credits answer the runtime will read.
pub(super) const MAX_CREDITS_BYTES: usize = 64 * 1024;

/// Where an account's remaining credits are read.
pub(super) const CREDITS_PATH: &str = "/coding-agent/v1/credits";

/// Where the catalog a pasted key is checked against is read.
pub(super) const KEY_CHECK_PATH: &str = "/coding-agent/v1/models";

/// What a person is told when the gateway could not be asked about an account.
pub(super) const CREDITS_UNREACHABLE: &str = "failed to fetch credits from gateway";

/// What a person is told when the gateway answered with something unreadable.
pub(super) const CREDITS_UNREADABLE: &str = "invalid JSON response from gateway";

/// What a person is told when the gateway answered with the wrong shape.
pub(super) const CREDITS_UNEXPECTED: &str = "unexpected response format from gateway";

/// The model the runtime asks for when nothing names one.
///
/// The gateway decides this rather than any surface built on it: an embedder
/// that never reads a command line still needs a model to ask for, and every
/// one of them should ask for the same one.
pub const DEFAULT_MODEL: &str = "zai/glm-5.2";

/// Fixed low-cost model used for hosted-gateway session title generation.
pub const TITLE_MODEL: &str = "openai/gpt-5.6-luna";

/// Identifies the runtime to the gateway's referrer analytics.
pub(super) const REFERER: &str = "https://github.com/vercel-labs/trogonai";

/// The gateway's own protocol version, distinct from the language model spec.
pub(super) const PROTOCOL_VERSION: &str = "0.0.1";

/// The language model specification the request body is written against.
pub(super) const SPECIFICATION_VERSION: &str = "4";

/// How the runtime names itself to the gateway.
pub(crate) const USER_AGENT: &str = concat!("trogonai/", env!("CARGO_PKG_VERSION"));

/// Names the team a request is billed to.
pub(crate) const TEAM_HEADER: &str = "x-vercel-ai-gateway-team";
