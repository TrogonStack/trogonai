use trogon_sandbox_contract::{DomainRule, DomainRuleAction, MatchRule, NetworkPolicy, StringMatcher};

mod constants;
mod network_policy_validation_error;

use constants::{MAX_POLICY_ENTRIES, MAX_REQUEST_RULE_CONDITIONS};

pub use network_policy_validation_error::NetworkPolicyValidationError;

/// Validates a [`NetworkPolicy`] at lease-request time. `AllowAll`/`DenyAll` are
/// always valid; `UserDefined` has its match-rule regexes compiled so a
/// malformed one is rejected before the lease is dispatched to a worker. CIDR
/// ranges, forward URLs and domain patterns are parsed by their value objects
/// when the policy is deserialised, so they never reach this function. A rule
/// or denied domain that can never decide a connection is refused too (see
/// [`NetworkPolicy::first_shadowed_rule`]): its author meant it to do something.
/// So is a policy with more than [`MAX_POLICY_ENTRIES`] entries in any of its
/// lists, or a request rule with more than [`MAX_REQUEST_RULE_CONDITIONS`]
/// domains, methods or headers, which keeps that check, quadratic in the
/// entries, cheap.
pub fn validate_network_policy(policy: &NetworkPolicy) -> Result<(), NetworkPolicyValidationError> {
    let NetworkPolicy::UserDefined {
        rules,
        allow_ranges,
        deny_ranges,
        denied_domains,
        request_rules,
        ..
    } = policy
    else {
        return Ok(());
    };
    for (list, count) in [
        ("rules", rules.len()),
        ("allow_ranges", allow_ranges.len()),
        ("deny_ranges", deny_ranges.len()),
        ("denied_domains", denied_domains.len()),
        ("request_rules", request_rules.len()),
    ] {
        if count > MAX_POLICY_ENTRIES {
            return Err(NetworkPolicyValidationError::TooManyEntries {
                list,
                count,
                max: MAX_POLICY_ENTRIES,
            });
        }
    }
    for rule in request_rules {
        for (list, count) in [
            ("request rule domains", rule.domains.len()),
            ("request rule methods", rule.methods.len()),
            ("request rule headers", rule.headers.len()),
        ] {
            if count > MAX_REQUEST_RULE_CONDITIONS {
                return Err(NetworkPolicyValidationError::TooManyEntries {
                    list,
                    count,
                    max: MAX_REQUEST_RULE_CONDITIONS,
                });
            }
        }
    }
    if let Some(shadowed) = policy.first_shadowed_rule() {
        return Err(NetworkPolicyValidationError::ShadowedRule(Box::new(shadowed)));
    }

    for rule in rules {
        validate_domain_rule(rule)?;
    }

    Ok(())
}

fn validate_domain_rule(rule: &DomainRule) -> Result<(), NetworkPolicyValidationError> {
    match &rule.action {
        DomainRuleAction::PassThrough => Ok(()),
        DomainRuleAction::Transform(transform) => {
            for match_rule in &transform.match_rules {
                validate_match_rule(match_rule)?;
            }
            Ok(())
        }
        DomainRuleAction::Forward(forward) => {
            for match_rule in &forward.match_rules {
                validate_match_rule(match_rule)?;
            }
            Ok(())
        }
    }
}

fn validate_match_rule(match_rule: &MatchRule) -> Result<(), NetworkPolicyValidationError> {
    if let Some(StringMatcher::Regex(pattern)) = &match_rule.path {
        validate_regex(pattern)?;
    }
    for query_matcher in &match_rule.query_string {
        if let StringMatcher::Regex(pattern) = &query_matcher.value {
            validate_regex(pattern)?;
        }
    }
    for header_matcher in &match_rule.headers {
        if let StringMatcher::Regex(pattern) = &header_matcher.value {
            validate_regex(pattern)?;
        }
    }
    Ok(())
}

fn validate_regex(pattern: &str) -> Result<(), NetworkPolicyValidationError> {
    regex::Regex::new(pattern)
        .map(|_| ())
        .map_err(|source| NetworkPolicyValidationError::InvalidRegex {
            pattern: pattern.to_string(),
            source,
        })
}

#[cfg(test)]
mod tests;
