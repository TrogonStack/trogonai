use serde::{Deserialize, Serialize};

use crate::{DomainPattern, HeaderCondition, HttpMethod, PathPrefix, RequestRuleAction};

/// One per-request rule of a [`NetworkPolicy`](crate::NetworkPolicy), applied after the policy has let the
/// destination through.
///
/// Every condition that is set must hold: the request goes to one of `domains` (any destination when empty), uses
/// one of `methods` (any when empty), sits under `path_prefix` (any path when absent), and carries every header in
/// `headers`. The first matching rule decides, and a request no rule matches is allowed. The contract carries the
/// rule only; it does not evaluate it.
#[derive(Debug, Clone, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct RequestRule {
    pub action: RequestRuleAction,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<DomainPattern>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<HttpMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_prefix: Option<PathPrefix>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<HeaderCondition>,
}

impl RequestRule {
    /// Whether `earlier` matches every request this rule matches, so that,
    /// placed before it, it always decides first. Each condition of `earlier`
    /// must be at least as broad: its domains cover every domain of this rule,
    /// its methods include every method, its path prefix is this rule's or
    /// lies above it, and each of its header conditions is also one of this
    /// rule's.
    pub(crate) fn is_covered_by(&self, earlier: &Self) -> bool {
        let path = match (&earlier.path_prefix, &self.path_prefix) {
            (None, _) => true,
            (Some(wider), None) => wider.as_str() == "/",
            (Some(wider), Some(prefix)) => wider.covers(prefix.as_str()),
        };
        path && (earlier.methods.is_empty()
            || (!self.methods.is_empty() && self.methods.iter().all(|method| earlier.methods.contains(method))))
            && earlier.headers.iter().all(|condition| {
                self.headers.iter().any(|own| {
                    own.name == condition.name
                        && condition
                            .value
                            .as_ref()
                            .is_none_or(|value| own.value.as_ref() == Some(value))
                })
            })
            && (earlier.domains.is_empty()
                || (!self.domains.is_empty()
                    && self
                        .domains
                        .iter()
                        .all(|domain| earlier.domains.iter().any(|wider| domain.is_covered_by(wider)))))
    }
}
