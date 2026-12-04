//! Where gateway requests are sent, and which overrides are allowed to move them.

use std::fmt;

mod constants;
pub use constants::{BASE_URL_ENV, CHAT_URL_ENV, DEFAULT_ORIGIN};

/// A gateway origin, guaranteed to be one the runtime will send a credential to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayEndpoint(String);

impl Default for GatewayEndpoint {
    fn default() -> Self {
        Self::production()
    }
}

impl GatewayEndpoint {
    /// The hosted gateway.
    #[must_use]
    pub fn production() -> Self {
        Self(DEFAULT_ORIGIN.to_owned())
    }

    /// Accepts an override, or refuses it when it is not a loopback HTTP origin.
    #[must_use]
    pub fn from_override(raw: &str) -> Option<Self> {
        is_loopback_http(raw).then(|| Self(raw.trim_end_matches('/').to_owned()))
    }

    /// Accepts a recorded origin, or refuses it when the runtime would not bill against it.
    ///
    /// A session records the origin its generations were billed to and asks that
    /// origin about them later, so the check is on the way back in as well as on
    /// the way out.
    #[must_use]
    pub fn from_trusted(raw: &str) -> Option<Self> {
        Self::is_trusted_origin(raw).then(|| Self(raw.trim_end_matches('/').to_owned()))
    }

    /// Resolves an override if there is a usable one, and the hosted gateway otherwise.
    #[must_use]
    pub fn resolve(raw: Option<&str>) -> Self {
        raw.and_then(Self::from_override).unwrap_or_default()
    }

    /// The origin itself, with no trailing slash.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.0
    }

    /// Where a turn is sent.
    #[must_use]
    pub fn language_model_url(&self) -> String {
        format!("{}/v4/ai/language-model", self.0)
    }

    /// Where a typed evaluation request is sent.
    #[must_use]
    pub fn evaluation_model_url(&self) -> String {
        format!("{}/v4/ai/evaluation-model", self.0)
    }

    /// Where the model catalog is read.
    #[must_use]
    pub fn models_url(&self) -> String {
        format!("{}/v1/models", self.0)
    }

    /// Where one generation's billing record is looked up.
    #[must_use]
    pub fn generation_url(&self, generation: &trogonai_harness_types::GenerationId) -> String {
        format!("{}/v1/generation?id={}", self.0, generation.as_str())
    }

    /// Whether a recorded origin is one the runtime is willing to have billed against.
    #[must_use]
    pub fn is_trusted_origin(origin: &str) -> bool {
        origin == DEFAULT_ORIGIN || is_loopback_http(origin)
    }
}

impl fmt::Display for GatewayEndpoint {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0)
    }
}

/// Where one turn is sent.
///
/// Its own type rather than a `String` off [`GatewayEndpoint`], because the
/// override that moves it answers a different question: [`BASE_URL_ENV`] moves
/// every request the runtime makes, and [`CHAT_URL_ENV`] moves only the turn, which is
/// what lets a local model be pointed at without the catalog, the credits and
/// the billing lookups following it there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatUrl(String);

impl Default for ChatUrl {
    fn default() -> Self {
        Self::of(&GatewayEndpoint::production())
    }
}

impl ChatUrl {
    /// Where a turn sent to `endpoint` goes.
    #[must_use]
    pub fn of(endpoint: &GatewayEndpoint) -> Self {
        Self(endpoint.language_model_url())
    }

    /// Accepts an override, or refuses it when it is not a loopback HTTP URL.
    ///
    /// The turn carries the bearer token and everything the model is being
    /// shown, which is the largest thing the runtime ever sends, so the same rule the
    /// origin override is held to applies here and for the same reason.
    #[must_use]
    pub fn from_override(raw: &str) -> Option<Self> {
        is_loopback_http(raw).then(|| Self(raw.to_owned()))
    }

    /// Resolves an override if there is a usable one, and `fallback` otherwise.
    #[must_use]
    pub fn resolve(fallback: Self, raw: Option<&str>) -> Self {
        raw.and_then(Self::from_override).unwrap_or(fallback)
    }

    /// The URL itself.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChatUrl {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0)
    }
}

/// Where the agent sends a turn, reading [`CHAT_URL_ENV`] when it is set.
#[must_use]
pub fn agent_chat_url(chat_url_override: Option<&str>) -> ChatUrl {
    ChatUrl::resolve(ChatUrl::default(), chat_url_override)
}

/// Chat URL exactly as the request path resolves it, including the E2E
/// loopback override.
///
/// Invalid overrides fall back to `default_url` so launch warming never fails on configuration.
#[must_use]
pub fn resolve_chat_url_for_warmup(default_url: &str, chat_url_override: Option<&str>) -> ChatUrl {
    ChatUrl::resolve(
        ChatUrl::from_override(default_url).unwrap_or_else(|| ChatUrl(default_url.to_owned())),
        chat_url_override,
    )
}

/// Whether `url` is plain HTTP to this machine on an explicit port.
///
/// Every clause is load-bearing. Userinfo is refused because `http://127.0.0.1@evil`
/// reads as loopback to a person and resolves to `evil` to a client. An explicit
/// port is required because a bare host would let `http://localhost` mean port 80,
/// which is not a port a test gateway is ever deliberately started on.
fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = strip_http_scheme(url) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    let Some((host, port)) = authority.rsplit_once(':') else {
        return false;
    };
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    host == "127.0.0.1" || host == "[::1]" || host.eq_ignore_ascii_case("localhost")
}

/// Removes a case-insensitive `http://` prefix, and only that scheme.
fn strip_http_scheme(url: &str) -> Option<&str> {
    const SCHEME: &str = "http://";
    let (scheme, rest) = url.split_at_checked(SCHEME.len())?;
    scheme.eq_ignore_ascii_case(SCHEME).then_some(rest)
}

#[cfg(test)]
mod tests;
