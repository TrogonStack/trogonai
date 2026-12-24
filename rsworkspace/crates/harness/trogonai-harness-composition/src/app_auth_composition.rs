//! What the interactive application says when a prompt has no credential.

use std::borrow::Cow;

use trogonai_harness_auth::configured_credentials::{
    ConfiguredProviderCredentials, credential_remedy, missing_credential_help,
};
use trogonai_harness_auth::{
    MISSING_CHATGPT_INTERACTIVE_CREDENTIAL_MESSAGE, MISSING_GROK_INTERACTIVE_CREDENTIAL_MESSAGE,
    MISSING_INTERACTIVE_CREDENTIAL_MESSAGE,
};
use trogonai_harness_types::{NoticeTone, ProviderId, SemanticNotice};

/// What the interactive app says when a prompt for `provider` finds no
/// credential.
///
/// A configured provider that reads a key names that key and how to give it,
/// the same text `trogonai-agent ask` and `doctor` print, because signing in
/// to the gateway would leave it no better off. Every other route keeps its
/// interactive sign-in text.
#[must_use]
pub fn missing_prompt_credential_message(
    provider: ProviderId,
    configured: &dyn ConfiguredProviderCredentials,
) -> Cow<'static, str> {
    match provider {
        ProviderId::Gateway => Cow::Borrowed(MISSING_INTERACTIVE_CREDENTIAL_MESSAGE),
        ProviderId::Codex => Cow::Borrowed(MISSING_CHATGPT_INTERACTIVE_CREDENTIAL_MESSAGE),
        ProviderId::Grok => Cow::Borrowed(MISSING_GROK_INTERACTIVE_CREDENTIAL_MESSAGE),
        ProviderId::Configured(_) => missing_credential_help(provider, configured),
    }
}

/// The notice that refuses a prompt before it is shown as started, when
/// `provider` reads a key and none resolved.
///
/// Returns `None` when the prompt may go ahead: a credential is in hand, or
/// the route is not a configured provider that reads one (the gateway and
/// subscription routes run their own sign-in flow, and a configured provider
/// that sends no key needs none).
#[must_use]
pub fn missing_prompt_credential_refusal(
    provider: ProviderId,
    has_credential: bool,
    configured: &dyn ConfiguredProviderCredentials,
) -> Option<SemanticNotice> {
    if has_credential || credential_remedy(provider, configured).is_none() {
        return None;
    }
    Some(SemanticNotice::new(
        "auth",
        NoticeTone::Warning,
        missing_prompt_credential_message(provider, configured),
    ))
}

#[cfg(test)]
#[path = "app_auth_composition_tests.rs"]
mod tests;
