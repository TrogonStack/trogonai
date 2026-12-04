/// Why a user-defined network policy was refused before dispatch.
#[derive(Debug, thiserror::Error)]
pub enum NetworkPolicyValidationError {
    #[error("invalid regex '{pattern}': {source}")]
    InvalidRegex {
        pattern: String,
        #[source]
        source: regex::Error,
    },
    #[error("the policy has {count} {list}, more than the {max} allowed")]
    TooManyEntries {
        list: &'static str,
        count: usize,
        max: usize,
    },
    #[error("{0}. Remove it.")]
    ShadowedRule(Box<trogon_sandbox_contract::ShadowedRule>),
}
