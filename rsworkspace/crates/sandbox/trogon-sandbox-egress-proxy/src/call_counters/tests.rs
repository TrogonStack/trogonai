use std::time::Duration;

use trogon_sandbox_contract::{CallLimit, RequestRuleAction};

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn admit(counters: &Arc<CallCounters>, rule: &RequestRule, limit: CallLimit, now: Instant) -> bool {
    counters.reserve(rule, limit, now).map(CallSlot::commit).is_some()
}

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
    let counters = Arc::<CallCounters>::default();
    let start = Instant::now();
    assert!(admit(&counters, &rule, limit, start));
    assert!(admit(&counters, &rule, limit, start + Duration::from_secs(1)));
    assert!(!admit(&counters, &rule, limit, start + Duration::from_secs(59)));
    assert!(admit(&counters, &rule, limit, start + Duration::from_secs(60)));
    Ok(())
}

#[test]
fn a_restarted_proxy_counts_from_zero() -> TestResult {
    let limit = CallLimit::new(1, 3600)?;
    let rule = rule(limit);
    let now = Instant::now();
    let before_restart = Arc::<CallCounters>::default();
    assert!(admit(&before_restart, &rule, limit, now));
    assert!(!admit(&before_restart, &rule, limit, now));
    let after_restart = Arc::<CallCounters>::default();
    assert!(
        admit(&after_restart, &rule, limit, now),
        "counts live in the process, so a restart opens a new window"
    );
    Ok(())
}

#[test]
fn a_full_table_keeps_every_rule_whose_window_is_open() -> TestResult {
    let limit = CallLimit::new(1, 3600)?;
    let counters = Arc::<CallCounters>::default();
    let now = Instant::now();
    let first = rule(limit);
    assert!(admit(&counters, &first, limit, now));
    for index in 0..MAX_COUNTED_RULES {
        let other = RequestRule {
            path_prefix: Some(trogon_sandbox_contract::PathPrefix::new(format!("/{index}"))?),
            ..rule(limit)
        };
        assert!(admit(&counters, &other, limit, now));
    }
    assert!(
        !admit(&counters, &first, limit, now),
        "the first rule's spent window was kept"
    );
    Ok(())
}

#[test]
fn a_place_given_back_is_free_for_the_next_request() -> TestResult {
    let limit = CallLimit::new(1, 60)?;
    let rule = rule(limit);
    let counters = Arc::<CallCounters>::default();
    let now = Instant::now();
    let held = counters.reserve(&rule, limit, now).ok_or("expected a place")?;
    assert!(counters.reserve(&rule, limit, now).is_none(), "a held place counts");
    drop(held);
    assert!(admit(&counters, &rule, limit, now));
    assert!(!admit(&counters, &rule, limit, now), "a committed place stays spent");
    Ok(())
}

#[test]
fn a_place_given_back_after_its_window_closed_leaves_the_next_window_alone() -> TestResult {
    let limit = CallLimit::new(1, 60)?;
    let rule = rule(limit);
    let counters = Arc::<CallCounters>::default();
    let start = Instant::now();
    let late = counters.reserve(&rule, limit, start).ok_or("expected a place")?;
    let next = start + Duration::from_secs(60);
    assert!(admit(&counters, &rule, limit, next));
    drop(late);
    assert!(
        !admit(&counters, &rule, limit, next),
        "the old window's place was not taken from the new one"
    );
    Ok(())
}
