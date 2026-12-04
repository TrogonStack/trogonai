use serde::{Deserialize, Serialize};

use crate::{
    AllowRange, DeniedDomain, DomainRule, DomainRuleAction, IpRange, OpaqueTunnelPolicy, PatternTarget, RequestRule,
};

mod network_grant;
mod shadowed_rule;

pub use network_grant::NetworkGrant;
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
    /// The egress this policy lets through with no per-connection decision: every destination under `AllowAll`,
    /// otherwise each pass-through rule, each allow range and, when they are allowed, opaque tunnels. `DenyAll`
    /// grants nothing.
    pub fn grants(&self) -> Vec<NetworkGrant> {
        let Self::UserDefined {
            rules,
            allow_ranges,
            opaque_tunnels,
            ..
        } = self
        else {
            return match self {
                Self::AllowAll => vec![NetworkGrant::Everything],
                _ => Vec::new(),
            };
        };
        let passing = rules
            .iter()
            .filter(|rule| matches!(rule.action, DomainRuleAction::PassThrough))
            .map(|rule| NetworkGrant::PassThrough {
                domain: rule.domain.clone(),
            });
        let ranges = allow_ranges
            .iter()
            .map(|range| NetworkGrant::AddressRange { range: range.clone() });
        let tunnels = opaque_tunnels.is_allow().then_some(NetworkGrant::OpaqueTunnels);
        passing.chain(ranges).chain(tunnels).collect()
    }

    /// The first entry of a user-defined policy that can never decide a connection, if any.
    ///
    /// Denied domains are checked first, so a denial wins over every rule. Domain rules are tried in order and the
    /// first match decides. So these entries decide nothing:
    ///
    /// - a denied domain another denied domain already covers (of two that are the same, the later one);
    /// - a rule a denied domain covers;
    /// - a rule an earlier rule covers;
    /// - a rule for a single address a deny range holds;
    /// - an allow range that lies inside a deny range;
    /// - a request rule an earlier request rule matches every request of, since the first matching request rule
    ///   decides.
    ///
    /// An IPv4-mapped range counts as the IPv4 range it spells (see [`IpRange`]). Other IPv6 forms that carry IPv4
    /// addresses, such as NAT64 or 6to4 ranges, are compared as IPv6, so one inside an IPv4 deny range is not found,
    /// though the proxy may refuse it. The check refuses less than the proxy blocks, never more.
    ///
    /// Only coverage that holds for every destination counts. A rule that is only partly covered still decides
    /// what the rest of it names.
    pub fn first_shadowed_rule(&self) -> Option<ShadowedRule> {
        let Self::UserDefined {
            rules,
            allow_ranges,
            deny_ranges,
            denied_domains,
            request_rules,
            ..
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
            if let PatternTarget::Exact(host) = entry.domain.target()
                && let Some(address) = host.as_ip()
                && let Some((deny, range)) = deny_ranges
                    .iter()
                    .enumerate()
                    .find(|(_, range)| range.contains(address))
            {
                return Some(ShadowedRule::DeniedAddress {
                    rule,
                    rule_domain: entry.domain.clone(),
                    deny,
                    deny_range: range.clone(),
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
        for (range, allow) in allow_ranges.iter().enumerate() {
            if let Some((deny, denied)) = deny_ranges
                .iter()
                .enumerate()
                .find(|(_, denied)| allow.cidr().is_within(denied))
            {
                return Some(ShadowedRule::AllowRangeDenied {
                    range,
                    allow_range: allow.clone(),
                    deny,
                    deny_range: denied.clone(),
                });
            }
        }
        for (covered, rule) in request_rules.iter().enumerate() {
            if let Some(by) = request_rules[..covered]
                .iter()
                .position(|earlier| rule.is_covered_by(earlier))
            {
                return Some(ShadowedRule::RequestRule { covered, by });
            }
        }
        None
    }
}
