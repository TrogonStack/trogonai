use trogonai_harness_types::CredentialSource;

/// The order credentials are offered in, which is the order they resolve in.
///
/// [`CredentialSource::HostManaged`] is deliberately absent: nothing a person
/// can pick from this screen grants host authority, and nothing they pick can
/// take it away.
pub const CREDENTIAL_SOURCE_ORDER: [CredentialSource; 6] = [
    CredentialSource::VercelOidcToken,
    CredentialSource::AiGatewayApiKey,
    CredentialSource::TrogonaiLogin,
    CredentialSource::StoredKey,
    CredentialSource::ChatgptSubscription,
    CredentialSource::GrokSubscription,
];

/// How much of a team name a person is allowed to type before the field stops
/// taking bytes.
///
/// A filter over a list of teams somebody belongs to, so the ceiling is there to
/// bound the buffer rather than because any real query approaches it.
pub const MAX_TEAM_QUERY_BYTES: usize = 256;
