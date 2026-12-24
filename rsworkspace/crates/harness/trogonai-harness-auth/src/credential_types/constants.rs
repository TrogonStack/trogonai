/// The variable holding a workload identity token, in a deployment.
pub const OIDC_TOKEN_VARIABLE: &str = "VERCEL_OIDC_TOKEN";

/// The variable holding a gateway API key.
pub const API_KEY_VARIABLE: &str = "AI_GATEWAY_API_KEY";

/// What a person is told the stored key is kept in.
///
/// Both names agree on each platform.
pub const STORED_KEY_BACKEND_LABEL: &str = backend_label!();

/// What the runtime says when it has no credential at all, at the command line.
pub const MISSING_CREDENTIAL_MESSAGE: &str = "trogonai-agent needs access to Vercel AI Gateway. Run trogonai-agent login to sign in, trogonai-agent setup to use an API key, or set AI_GATEWAY_API_KEY.";

/// What the runtime says when it has no credential at all, inside a session.
pub const MISSING_INTERACTIVE_CREDENTIAL_MESSAGE: &str = "trogonai-agent needs access to Vercel AI Gateway. Run /login to sign in, /provider to use an API key, or set AI_GATEWAY_API_KEY.";

/// What the runtime says when the selected configured provider has no credential and its
/// definition does not say where one would come from.
pub const MISSING_CONFIGURED_CREDENTIAL_MESSAGE: &str = "A configured provider is selected but unavailable. Check the providers section of your settings; no other credential was selected.";

/// What the runtime says when a Codex route has no subscription login, at the command line.
pub const MISSING_CHATGPT_CREDENTIAL_MESSAGE: &str =
    "trogonai-agent needs a Codex subscription login for this model. Run trogonai-agent login codex.";

/// What the runtime says when a Codex route has no subscription login, inside a session.
pub const MISSING_CHATGPT_INTERACTIVE_CREDENTIAL_MESSAGE: &str =
    "Codex needs a subscription login. Run /login, open Connections, then choose Codex subscription.";

/// What the runtime says when a Grok route has no subscription login, at the command line.
pub const MISSING_GROK_CREDENTIAL_MESSAGE: &str =
    "trogonai-agent needs a Grok subscription login for this model. Run trogonai-agent login grok.";

/// What the runtime says when a Grok route has no subscription login, inside a session.
pub const MISSING_GROK_INTERACTIVE_CREDENTIAL_MESSAGE: &str =
    "Grok needs a subscription login. Run /login, open Connections, then choose Grok subscription.";

/// What the runtime says when a key is saved and the store would not hand it over.
pub const UNREADABLE_STORE_MESSAGE: &str = concat!(
    "trogonai-agent could not read the stored API key from ",
    backend_label!(),
    ". A key may be saved but unreadable. Set TROGONAI_AGENT_TRACE_LOG for the failing step, or set AI_GATEWAY_API_KEY."
);

/// What the runtime says when the embedding host authorizes requests itself.
pub const HOST_MANAGED_AUTH_MESSAGE: &str = "Authentication is managed by the host.";
