//! Capability matching for the profiles this worker advertises: which requirements a network or
//! filesystem policy places on a worker, and whether a profile meets a set of requirements.

use trogon_sandbox_contract::{
    CapabilityNeed, CapabilityRequirements, DomainRuleAction, EgressEnforcementLevel, FsPolicy, NetworkPolicy,
};

fn need(required: bool) -> CapabilityNeed {
    CapabilityNeed::from(required)
}

fn is_cidr_only(policy: &NetworkPolicy) -> bool {
    match policy {
        NetworkPolicy::UserDefined {
            rules,
            allow_ranges,
            deny_ranges,
            denied_domains,
            request_rules,
            ..
        } => {
            rules.is_empty()
                && denied_domains.is_empty()
                && request_rules.is_empty()
                && !(allow_ranges.is_empty() && deny_ranges.is_empty())
        }
        NetworkPolicy::AllowAll | NetworkPolicy::DenyAll => false,
    }
}

fn any_rule_action(policy: &NetworkPolicy, pick: impl Fn(&DomainRuleAction) -> bool) -> bool {
    match policy {
        NetworkPolicy::AllowAll | NetworkPolicy::DenyAll => false,
        NetworkPolicy::UserDefined { rules, .. } => rules.iter().any(|rule| pick(&rule.action)),
    }
}

/// Whether the proxy must terminate TLS to enforce `policy`.
pub(crate) fn requires_tls_intercept(policy: &NetworkPolicy) -> bool {
    any_rule_action(policy, |action| {
        matches!(action, DomainRuleAction::Transform(_) | DomainRuleAction::Forward(_))
    })
}

/// Adds what a policy needs from a worker to a set of requirements.
pub(crate) trait PolicyRequirements: Sized {
    fn with_network_policy(self, policy: &NetworkPolicy) -> Self;
    fn with_fs_policy(self, policy: &FsPolicy) -> Self;
}

impl PolicyRequirements for CapabilityRequirements {
    fn with_network_policy(mut self, policy: &NetworkPolicy) -> Self {
        let domain_allowlist = matches!(policy, NetworkPolicy::UserDefined { .. }) && !is_cidr_only(policy);
        self.needs_domain_allowlist = need(self.needs_domain_allowlist.is_required() || domain_allowlist);
        self.needs_cidr_allowlist = need(self.needs_cidr_allowlist.is_required() || is_cidr_only(policy));
        let level = match policy {
            NetworkPolicy::AllowAll => None,
            NetworkPolicy::DenyAll | NetworkPolicy::UserDefined { .. } => Some(EgressEnforcementLevel::BestEffort),
        };
        if level.is_some() {
            self.min_egress_enforcement = self.min_egress_enforcement.max(level);
        }
        self.needs_tls_intercept = need(self.needs_tls_intercept.is_required() || requires_tls_intercept(policy));
        let substitutes = any_rule_action(policy, |action| matches!(action, DomainRuleAction::Transform(_)));
        self.needs_secret_substitution = need(self.needs_secret_substitution.is_required() || substitutes);
        self
    }

    fn with_fs_policy(mut self, policy: &FsPolicy) -> Self {
        self.needs_fs_policy = need(self.needs_fs_policy.is_required() || !policy.is_empty());
        self
    }
}
