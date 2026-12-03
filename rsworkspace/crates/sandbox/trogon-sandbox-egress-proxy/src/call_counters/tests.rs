use std::time::Duration;

use trogon_sandbox_contract::{CallLimit, RequestRuleAction};

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn rule(limit: CallLimit) -> RequestRule {
    RequestRule {
        action: RequestRuleAction::AllowUpTo(limit),
        domains: Vec::new(),
        methods: Vec::new(),
        path_prefix: None,
        headers: Vec::new(),
    }
}

#[test]
fn a_window_admits_up_to_the_maximum_then_opens_again_once_it_is_over() -> TestResult {
    let limit = CallLimit::new(2, 60)?;
    let rule = rule(limit);
    let counters = CallCounters::default();
    let start = Instant::now();
    assert!(counters.admit(&rule, limit, start));
    assert!(counters.admit(&rule, limit, start + Duration::from_secs(1)));
    assert!(!counters.admit(&rule, limit, start + Duration::from_secs(59)));
    assert!(counters.admit(&rule, limit, start + Duration::from_secs(60)));
    Ok(())
}

#[test]
fn a_restarted_proxy_counts_from_zero() -> TestResult {
    let limit = CallLimit::new(1, 3600)?;
    let rule = rule(limit);
    let now = Instant::now();
    let before_restart = CallCounters::default();
    assert!(before_restart.admit(&rule, limit, now));
    assert!(!before_restart.admit(&rule, limit, now));
    let after_restart = CallCounters::default();
    assert!(
        after_restart.admit(&rule, limit, now),
        "counts live in the process, so a restart opens a new window"
    );
    Ok(())
}

#[test]
fn a_full_table_keeps_every_rule_whose_window_is_open() -> TestResult {
    let limit = CallLimit::new(1, 3600)?;
    let counters = CallCounters::default();
    let now = Instant::now();
    let first = rule(limit);
    assert!(counters.admit(&first, limit, now));
    for index in 0..MAX_COUNTED_RULES {
        let other = RequestRule {
            path_prefix: Some(trogon_sandbox_contract::PathPrefix::new(format!("/{index}"))?),
            ..rule(limit)
        };
        assert!(counters.admit(&other, limit, now));
    }
    assert!(
        !counters.admit(&first, limit, now),
        "the first rule's spent window was kept"
    );
    Ok(())
}
