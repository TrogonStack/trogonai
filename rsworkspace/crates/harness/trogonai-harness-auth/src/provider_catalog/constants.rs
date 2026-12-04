use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::provider::ProviderId;

use super::ProviderEntry;

/// Every route, in the order a picker offers them.
pub const PROVIDERS: [ProviderEntry; 3] = [
    ProviderEntry {
        id: ProviderId::Gateway,
        slug: "vercel",
        aliases: &["gateway", "ai-gateway"],
        name: "Vercel AI Gateway",
        route_name: "Vercel AI Gateway",
        description: "Vercel account or AI Gateway billing",
        subscription: false,
        login_source: CredentialSource::TrogonaiLogin,
    },
    ProviderEntry {
        id: ProviderId::Codex,
        slug: "codex",
        aliases: &[],
        name: "Codex",
        route_name: "Codex subscription",
        description: "ChatGPT Plus, Pro, Business, Enterprise, or Edu subscription",
        subscription: true,
        login_source: CredentialSource::ChatgptSubscription,
    },
    ProviderEntry {
        id: ProviderId::Grok,
        slug: "grok",
        aliases: &[],
        name: "Grok",
        route_name: "Grok subscription",
        description: "SuperGrok or X Premium subscription",
        subscription: true,
        login_source: CredentialSource::GrokSubscription,
    },
];
