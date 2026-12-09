use std::fmt;

use crate::{AllowRange, DeniedDomain, DomainPattern, IpRange};

/// An entry of a [`NetworkPolicy`](crate::NetworkPolicy) that can never decide a connection, with the entry that
/// decides everything it names instead. Positions count from zero within their list.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum ShadowedRule {
    /// `rules[covered]` names only destinations the earlier `rules[by]` matches first.
    Rule {
        covered: usize,
        covered_domain: DomainPattern,
        by: usize,
        by_domain: DomainPattern,
    },
    /// `rules[rule]` names only destinations `denied_domains[denied]` refuses.
    Denied {
        rule: usize,
        rule_domain: DomainPattern,
        denied: usize,
        denied_entry: DeniedDomain,
    },
    /// `rules[rule]` names a single address `deny_ranges[deny]` refuses.
    DeniedAddress {
        rule: usize,
        rule_domain: DomainPattern,
        deny: usize,
        deny_range: IpRange,
    },
    /// `allow_ranges[range]` lies inside `deny_ranges[deny]`, which refuses every address it holds.
    AllowRangeDenied {
        range: usize,
        allow_range: AllowRange,
        deny: usize,
        deny_range: IpRange,
    },
    /// `request_rules[covered]` matches only requests the earlier `request_rules[by]` matches first.
    RequestRule { covered: usize, by: usize },
    /// `denied_domains[covered]` refuses only destinations `denied_domains[by]` refuses already.
    DeniedDomain {
        covered: usize,
        covered_entry: DeniedDomain,
        by: usize,
        by_entry: DeniedDomain,
    },
}

impl fmt::Display for ShadowedRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rule {
                covered,
                covered_domain,
                by,
                by_domain,
            } => write!(
                formatter,
                "rules[{covered}] (\"{covered_domain}\") never applies: the earlier rules[{by}] (\"{by_domain}\") matches every destination it names"
            ),
            Self::Denied {
                rule,
                rule_domain,
                denied,
                denied_entry,
            } => write!(
                formatter,
                "rules[{rule}] (\"{rule_domain}\") never applies: denied_domains[{denied}] (\"{denied_entry}\") refuses every destination it names"
            ),
            Self::DeniedAddress {
                rule,
                rule_domain,
                deny,
                deny_range,
            } => write!(
                formatter,
                "rules[{rule}] (\"{rule_domain}\") never applies: deny_ranges[{deny}] (\"{}\") refuses its address",
                deny_range.as_str()
            ),
            Self::AllowRangeDenied {
                range,
                allow_range,
                deny,
                deny_range,
            } => write!(
                formatter,
                "allow_ranges[{range}] (\"{}\") never allows anything: it lies inside deny_ranges[{deny}] (\"{}\")",
                allow_range.as_str(),
                deny_range.as_str()
            ),
            Self::RequestRule { covered, by } => write!(
                formatter,
                "request_rules[{covered}] never applies: the earlier request_rules[{by}] matches every request it matches"
            ),
            Self::DeniedDomain {
                covered,
                covered_entry,
                by,
                by_entry,
            } => write!(
                formatter,
                "denied_domains[{covered}] (\"{covered_entry}\") decides nothing: denied_domains[{by}] (\"{by_entry}\") already refuses every destination it names"
            ),
        }
    }
}
