//! Which model names a session.

use trogonai_harness_types::ProviderId;

/// The model a session on `provider` is titled with: each built-in route's own
/// fast title model.
///
/// A configured provider has none. Titling with the session's own model costs
/// a full model call, and on a reasoning model that call spends its small
/// output budget thinking and usually returns no title at all, so the session
/// keeps the title taken from its first prompt instead.
#[must_use]
pub fn title_model(provider: ProviderId) -> Option<&'static str> {
    match provider {
        ProviderId::Gateway => Some(crate::TITLE_MODEL),
        ProviderId::Codex => Some(crate::CODEX_TITLE_MODEL),
        ProviderId::Grok => Some(crate::GROK_TITLE_MODEL),
        ProviderId::Configured(_) => None,
    }
}

#[cfg(test)]
mod tests;
