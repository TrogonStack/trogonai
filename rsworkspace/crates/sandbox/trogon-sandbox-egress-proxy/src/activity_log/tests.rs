use trogon_sandbox_contract::{MAX_ACTIVITY_BINDINGS, MAX_ACTIVITY_DESTINATIONS};

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn a_destination_adds_up_what_was_done_with_it() -> TestResult {
    let log = ActivityLog::new();
    let github = SecretName::new("github")?;
    log.connected("API.example.test", 443);
    log.requested("api.example.test", 443, [&github]);
    log.requested("api.example.test", 443, [&github]);
    log.sent("api.example.test", 443, 120);
    log.denied("api.example.test", 443);
    let summary = log.summary();
    assert_eq!(summary.destinations.len(), 1);
    let seen = &summary.destinations[0];
    assert_eq!((seen.host.as_str(), seen.port), ("api.example.test", 443));
    assert_eq!(
        (seen.connections, seen.requests, seen.denied, seen.bytes_sent),
        (1, 2, 1, 120)
    );
    assert_eq!(seen.bindings, vec![github]);
    Ok(())
}

#[test]
fn the_summary_lists_the_most_recent_destination_first() {
    let log = ActivityLog::new();
    log.connected("first.test", 443);
    log.connected("second.test", 443);
    log.denied("first.test", 443);
    let hosts: Vec<String> = log.summary().destinations.into_iter().map(|d| d.host).collect();
    assert_eq!(hosts, vec!["first.test".to_string(), "second.test".to_string()]);
}

#[test]
fn the_summary_and_the_log_stay_bounded() -> TestResult {
    let log = ActivityLog::new();
    for n in 0..=MAX_TRACKED_DESTINATIONS {
        log.connected(&format!("d{n}.test"), 443);
    }
    assert_eq!(log.destinations().len(), MAX_TRACKED_DESTINATIONS);
    assert!(!log.destinations().contains_key(&("d0.test".to_string(), 443)));
    let summary = log.summary();
    assert_eq!(summary.destinations.len(), MAX_ACTIVITY_DESTINATIONS);
    assert_eq!(
        summary.omitted,
        u64::try_from(MAX_TRACKED_DESTINATIONS - MAX_ACTIVITY_DESTINATIONS)?
    );

    let names = (0..=MAX_ACTIVITY_BINDINGS)
        .map(|n| SecretName::new(format!("b{n}")))
        .collect::<Result<Vec<_>, _>>()?;
    log.requested("bound.test", 443, &names);
    let bound = log.summary().destinations.into_iter().find(|d| d.host == "bound.test");
    assert_eq!(bound.map(|d| d.bindings.len()), Some(MAX_ACTIVITY_BINDINGS));
    Ok(())
}
