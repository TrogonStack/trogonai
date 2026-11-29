//! Column contents for the `/provider` picker.

use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::provider::ProviderId;

use crate::provider_catalog::PROVIDERS;

mod constants;
use constants::KEY_FIELD_BULLET;
pub use constants::{
    KEY_FIELD_PLACEHOLDER, KEY_FIELD_PREFIX, MAX_COLUMN_OPTIONS, MAX_KEY_FIELD_BYTES, MAX_KEY_MASK_GLYPHS,
    MAX_PROVIDER_OPTIONS, MAX_TEAM_OPTIONS,
};

/// How a provider is authenticated.
///
/// Subscription providers expose no methods; choosing one acts directly instead
/// of opening the method column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    /// Browser sign-in that yields an trogonai-agent login session.
    OAuth,
    /// A pasted AI Gateway key held in the keychain or profile.
    ApiKey,
}

/// Renders the API key entry field into `out`.
#[must_use]
pub fn write_key_field(out: &mut [u8; MAX_KEY_FIELD_BYTES], mask_count: usize) -> &str {
    let prefix_len = KEY_FIELD_PREFIX.len();
    out[..prefix_len].copy_from_slice(KEY_FIELD_PREFIX.as_bytes());
    let mut end = prefix_len;
    if mask_count == 0 {
        let placeholder_len = KEY_FIELD_PLACEHOLDER.len();
        out[end..end + placeholder_len].copy_from_slice(KEY_FIELD_PLACEHOLDER.as_bytes());
        end += placeholder_len;
    } else {
        for _ in 0..mask_count.min(MAX_KEY_MASK_GLYPHS) {
            let bullet_len = KEY_FIELD_BULLET.len();
            out[end..end + bullet_len].copy_from_slice(KEY_FIELD_BULLET.as_bytes());
            end += bullet_len;
        }
    }
    std::str::from_utf8(&out[..end]).expect("the picker field is valid UTF-8")
}

/// The key-source column: detected keys to switch to, or `new` to paste one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeySource {
    /// `AI_GATEWAY_API_KEY` handed to the runtime through the environment.
    Env,
    /// The key the runtime saved itself when one was pasted.
    Saved,
    /// Paste a key the runtime does not have yet.
    New,
}

/// The slug a key-source row writes into the composer.
#[must_use]
pub const fn key_source_slug(source: KeySource) -> &'static str {
    match source {
        KeySource::Env => "env",
        KeySource::Saved => "saved",
        KeySource::New => "new",
    }
}

/// Row annotation: where the key comes from, with `current` appended when it
/// is the active credential.
#[must_use]
pub const fn key_source_annotation(source: KeySource, current: bool) -> &'static str {
    match source {
        KeySource::Env if current => "AI_GATEWAY_API_KEY · current",
        KeySource::Env => "AI_GATEWAY_API_KEY",
        KeySource::Saved if current => "saved by trogonai · current",
        KeySource::Saved => "saved by trogonai",
        KeySource::New => "paste a key",
    }
}

/// Parses a key-source slug written into the composer.
#[must_use]
pub fn parse_key_source(value: &str) -> Option<KeySource> {
    [KeySource::Env, KeySource::Saved, KeySource::New]
        .into_iter()
        .find(|&source| value.eq_ignore_ascii_case(key_source_slug(source)))
}

/// Which credential source a key-source row selects.
#[must_use]
pub const fn key_source_credential(source: KeySource) -> Option<CredentialSource> {
    match source {
        KeySource::Env => Some(CredentialSource::AiGatewayApiKey),
        KeySource::Saved => Some(CredentialSource::StoredKey),
        KeySource::New => None,
    }
}

/// The slug a method row writes into the composer.
#[must_use]
pub const fn method_slug(method: Method) -> &'static str {
    match method {
        Method::OAuth => "oauth",
        Method::ApiKey => "api-key",
    }
}

/// Parses a method slug written into the composer.
#[must_use]
pub fn parse_method(value: &str) -> Option<Method> {
    if value.eq_ignore_ascii_case(method_slug(Method::OAuth)) {
        return Some(Method::OAuth);
    }
    if value.eq_ignore_ascii_case(method_slug(Method::ApiKey)) {
        return Some(Method::ApiKey);
    }
    None
}

fn provider_visible(id: ProviderId) -> bool {
    if cfg!(target_family = "wasm") {
        id != ProviderId::Grok
    } else {
        true
    }
}

/// Writes the visible provider slugs into `out` and returns how many landed.
#[must_use]
pub fn provider_options(out: &mut [&'static str; MAX_PROVIDER_OPTIONS]) -> usize {
    let mut count = 0;
    for entry in &PROVIDERS {
        if !provider_visible(entry.id) {
            continue;
        }
        out[count] = entry.slug;
        count += 1;
    }
    count
}

/// The methods a provider exposes in the method column.
#[must_use]
pub const fn provider_methods(id: ProviderId) -> &'static [Method] {
    match id {
        ProviderId::Gateway => &[Method::OAuth, Method::ApiKey],
        ProviderId::Codex | ProviderId::Grok | ProviderId::Configured(_) => &[],
    }
}

/// Whether `source` is one of the ways `method` can be satisfied.
#[must_use]
pub const fn method_matches_source(method: Method, source: CredentialSource) -> bool {
    match method {
        Method::OAuth => {
            matches!(
                source,
                CredentialSource::TrogonaiLogin | CredentialSource::VercelOidcToken
            )
        }
        Method::ApiKey => {
            matches!(source, CredentialSource::AiGatewayApiKey | CredentialSource::StoredKey)
        }
    }
}

#[cfg(test)]
mod tests;
