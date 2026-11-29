//! Which routes a person can sign in to, and what each one is called.

use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::provider::ProviderId;

mod constants;
pub use constants::PROVIDERS;

/// Everything the product says about one route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderEntry {
    /// The route this entry describes.
    pub id: ProviderId,
    /// What a person writes to name the route.
    pub slug: &'static str,
    /// Other spellings accepted for the same route.
    ///
    /// Spelled out rather than derived, because a route that quietly answered
    /// to a name nobody published would be impossible to deprecate.
    pub aliases: &'static [&'static str],
    /// The route's product name.
    pub name: &'static str,
    /// The route as a sentence names it, which is not always its product name.
    pub route_name: &'static str,
    /// What a person is billed through on this route.
    pub description: &'static str,
    /// Whether the route is reached through a subscription rather than an
    /// account with billing of its own.
    pub subscription: bool,
    /// The credential origin signing in to this route produces.
    pub login_source: CredentialSource,
}

impl ProviderEntry {
    /// What the product says about one route.
    #[must_use]
    pub const fn of(id: ProviderId) -> Option<&'static Self> {
        match id {
            ProviderId::Gateway => Some(&PROVIDERS[0]),
            ProviderId::Codex => Some(&PROVIDERS[1]),
            ProviderId::Grok => Some(&PROVIDERS[2]),
            ProviderId::Configured(_) => None,
        }
    }

    /// Whether `value` names this route, by slug or by alias.
    #[must_use]
    pub fn answers_to(&self, value: &str) -> bool {
        if self.slug.eq_ignore_ascii_case(value) {
            return true;
        }
        self.aliases.iter().any(|alias| alias.eq_ignore_ascii_case(value))
    }
}

/// The route a written name refers to, case-insensitively.
///
/// Wider than [`ProviderId::parse`], which only reads the spelling a route is
/// persisted under: this also accepts the published names and their aliases,
/// because it answers a person rather than a file.
#[must_use]
pub fn parse(value: &str) -> Option<ProviderId> {
    PROVIDERS
        .iter()
        .find(|entry| entry.answers_to(value))
        .map(|entry| entry.id)
}

/// The route as a sentence names it.
#[must_use]
pub fn label(id: &ProviderId) -> &str {
    match ProviderEntry::of(*id) {
        Some(entry) => entry.route_name,
        None => id.label(),
    }
}

#[cfg(test)]
mod tests;
