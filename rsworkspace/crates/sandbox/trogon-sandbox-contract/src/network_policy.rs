use serde::{Deserialize, Serialize};

use crate::{AllowRange, DeniedDomain, DomainRule, IpRange, OpaqueTunnelPolicy, RequestRule};

mod shadowed_rule;

pub use shadowed_rule::ShadowedRule;

/// Egress firewall mode for a sandbox.
///
/// `AllowAll` is unrestricted egress (the provider default). `DenyAll` denies all outbound traffic, including DNS.
/// `UserDefined` is deny-by-default with explicit allow and deny IP ranges plus per-domain rules; `deny_ranges` and
/// `denied_domains` take precedence over `allow_ranges` and `rules`, so they can carve out exceptions, for example
/// allow the internet but block one internal CIDR, or allow `*.example.com` but deny `admin.example.com`. An
/// `allow_ranges` entry may name a single address and a port, which allows that destination on that port only. The
/// contract carries the policy only; it does not evaluate it.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    AllowAll,
    DenyAll,
    UserDefined {
        rules: Vec<DomainRule>,
        allow_ranges: Vec<AllowRange>,
        deny_ranges: Vec<IpRange>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        denied_domains: Vec<DeniedDomain>,
        /// Refused when omitted; always serialized, so an older reader that took omission to mean `Allow` never
        /// widens a policy written by a newer one.
        #[serde(default)]
        opaque_tunnels: OpaqueTunnelPolicy,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        request_rules: Vec<RequestRule>,
    },
}

impl NetworkPolicy {
    /// The first entry of a user-defined policy that can never decide a connection, if any.
    ///
    /// Denied domains are checked first, so a denial wins over every rule. Domain rules are tried in order and the
    /// first match decides. So these entries decide nothing:
    ///
    /// - a denied domain another denied domain already covers (of two that are the same, the later one);
    /// - a rule a denied domain covers;
    /// - a rule an earlier rule covers.
    ///
    /// Only coverage that holds for every destination counts. A rule that is only partly covered still decides
    /// what the rest of it names.
    pub fn first_shadowed_rule(&self) -> Option<ShadowedRule> {
        let Self::UserDefined {
            rules, denied_domains, ..
        } = self
        else {
            return None;
        };
        for (covered, entry) in denied_domains.iter().enumerate() {
            if let Some((by, other)) = denied_domains.iter().enumerate().find(|&(by, other)| {
                by != covered
                    && entry.as_pattern().is_covered_by(other.as_pattern())
                    && (entry != other || by < covered)
            }) {
                return Some(ShadowedRule::DeniedDomain {
                    covered,
                    covered_entry: entry.clone(),
                    by,
                    by_entry: other.clone(),
                });
            }
        }
        for (rule, entry) in rules.iter().enumerate() {
            if let Some((denied, other)) = denied_domains
                .iter()
                .enumerate()
                .find(|(_, other)| entry.domain.is_covered_by(other.as_pattern()))
            {
                return Some(ShadowedRule::Denied {
                    rule,
                    rule_domain: entry.domain.clone(),
                    denied,
                    denied_entry: other.clone(),
                });
            }
            if let Some((by, earlier)) = rules[..rule]
                .iter()
                .enumerate()
                .find(|(_, earlier)| entry.domain.is_covered_by(&earlier.domain))
            {
                return Some(ShadowedRule::Rule {
                    covered: rule,
                    covered_domain: entry.domain.clone(),
                    by,
                    by_domain: earlier.domain.clone(),
                });
            }
        }
        None
    }
}
