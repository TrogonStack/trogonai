//! Which provider routes are signed in on this machine.

use trogonai_harness_auth::AuthStatus;
use trogonai_harness_types::CredentialSource;

/// Whether the gateway-family route should appear among connected providers.
#[must_use]
pub fn gateway_provider_connected(auth: &AuthStatus) -> bool {
    match auth.active_source() {
        None => auth.gateway_connected(),
        Some(source) => {
            auth.gateway_connected()
                || !matches!(
                    source,
                    CredentialSource::ChatgptSubscription
                        | CredentialSource::GrokSubscription
                        | CredentialSource::Configured
                )
        }
    }
}

/// Whether the Codex subscription route should appear among connected providers.
#[must_use]
pub fn chatgpt_provider_connected(auth: &AuthStatus) -> bool {
    auth.chatgpt_connected() || auth.active_source() == Some(CredentialSource::ChatgptSubscription)
}

/// Whether the Grok subscription route should appear among connected providers.
#[must_use]
pub fn grok_provider_connected(auth: &AuthStatus) -> bool {
    auth.grok_connected() || auth.active_source() == Some(CredentialSource::GrokSubscription)
}

/// The comma-separated names a person reads on a status line.
pub fn write_connected_providers_text(out: &mut String, auth: &AuthStatus) {
    let mut wrote_provider = false;
    if gateway_provider_connected(auth) {
        out.push_str("Vercel AI Gateway");
        wrote_provider = true;
    }
    if chatgpt_provider_connected(auth) {
        if wrote_provider {
            out.push_str(", Codex");
        } else {
            out.push_str("Codex");
        }
        wrote_provider = true;
    }
    if grok_provider_connected(auth) {
        if wrote_provider {
            out.push_str(", Grok");
        } else {
            out.push_str("Grok");
        }
        wrote_provider = true;
    }
    if !wrote_provider {
        out.push_str("none");
    }
}

/// The slugs a `--json` caller reads in `connected_providers`.
pub fn write_connected_providers_json(out: &mut String, auth: &AuthStatus) {
    out.push('[');
    let mut wrote_provider = false;
    if gateway_provider_connected(auth) {
        out.push_str("\"vercel-ai-gateway\"");
        wrote_provider = true;
    }
    if chatgpt_provider_connected(auth) {
        if wrote_provider {
            out.push(',');
        }
        out.push_str("\"codex\"");
        wrote_provider = true;
    }
    if grok_provider_connected(auth) {
        if wrote_provider {
            out.push(',');
        }
        out.push_str("\"grok\"");
    }
    out.push(']');
}

#[cfg(test)]
mod tests;
