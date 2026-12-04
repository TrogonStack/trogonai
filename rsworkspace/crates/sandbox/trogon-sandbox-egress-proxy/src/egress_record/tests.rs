use std::collections::BTreeSet;
use std::time::Duration;

use trogon_sandbox_contract::{EgressAllowance, EgressCarriage, EgressCredential, SecretName};

use super::*;
use crate::activity_log::ActivityLog;
use crate::proxy_outcome::ProxyOutcome;
use crate::violation::tests::CollectingSink;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn published(sink: &CollectingSink) -> Result<Vec<(String, EgressRecord)>, serde_json::Error> {
    sink.taken()
        .into_iter()
        .map(|(subject, payload)| Ok((subject, serde_json::from_slice(&payload)?)))
        .collect()
}

type Flow = Result<(Arc<CollectingSink>, FlowRecords), Box<dyn std::error::Error>>;

fn records_with(limit: u32) -> Flow {
    noted_with(limit, None)
}

fn noted_with(limit: u32, activity: Option<Arc<ActivityLog>>) -> Flow {
    let sink = Arc::new(CollectingSink::default());
    let recorder = Arc::new(EgressRecorder::new(
        LeaseId::new("lease-1"),
        Arc::clone(&sink) as Arc<dyn ViolationSink>,
        ViolationRateLimit {
            max_events_per_window: limit,
            window: Duration::from_secs(3600),
            ..ViolationRateLimit::default()
        },
    ));
    let destination = AllowedDestination {
        host: Some("api.example.com".to_string()),
        port: 443,
        dest_ip: None,
        allowed_by: EgressAllowance::AllowAll,
    };
    let records = FlowRecords::new(Some(recorder), activity, destination, EgressCarriage::Terminated)
        .ok_or("the flow has a recorder")?;
    Ok((sink, records))
}

#[tokio::test]
async fn records_go_on_their_own_subject() -> TestResult {
    let (sink, records) = records_with(10)?;
    records.connection().await;
    let published = published(&sink)?;
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].0, "sandbox.egress.record.lease-1");
    assert_eq!(published[0].1.request, None);
    assert_eq!(published[0].1.carried, EgressCarriage::Terminated);
    Ok(())
}

#[tokio::test]
async fn a_spent_limit_drops_plain_records_and_the_next_one_counts_them() -> TestResult {
    let (sink, records) = records_with(1)?;
    let none = BTreeSet::new();
    records.connection().await;
    records.request("GET", "/a", &none, None, None).await;
    records.request("GET", "/b", &none, None, None).await;
    let streamed = BTreeSet::from([SecretName::new("api")?]);
    records.request("GET", "/c", &none, Some(&streamed), None).await;
    let published: Vec<EgressRecord> = published(&sink)?.into_iter().map(|(_, record)| record).collect();
    assert_eq!(published.len(), 2, "{published:?}");
    assert_eq!(published[0].dropped_before, 0);
    assert_eq!(published[1].bindings, vec![SecretName::new("api")?]);
    assert_eq!(published[1].dropped_before, 2);
    Ok(())
}

#[tokio::test]
async fn a_binding_named_in_the_head_and_the_body_is_listed_once() -> TestResult {
    let (sink, records) = records_with(10)?;
    let api = BTreeSet::from([SecretName::new("api")?]);
    let both = BTreeSet::from([SecretName::new("api")?, SecretName::new("registry")?]);
    records.request("PUT", "/x", &api, Some(&both), None).await;
    let published = published(&sink)?;
    assert_eq!(
        published[0].1.bindings,
        vec![SecretName::new("api")?, SecretName::new("registry")?]
    );
    Ok(())
}

#[tokio::test]
async fn a_request_that_carried_a_credential_is_recorded_past_the_limit() -> TestResult {
    let (sink, records) = records_with(0)?;
    records
        .request(
            "POST",
            "/token?code=1",
            &BTreeSet::new(),
            None,
            Some(EgressCredential::OidcToken),
        )
        .await;
    records.connection().await;
    let published = published(&sink)?;
    assert_eq!(published.len(), 1);
    let request = published[0].1.request.as_ref().ok_or("expected a request")?;
    assert_eq!(request.target(), "/token?\u{2026}");
    assert_eq!(published[0].1.credential, Some(EgressCredential::OidcToken));
    Ok(())
}

#[tokio::test]
async fn a_flow_notes_what_it_records_in_the_lease_activity() -> TestResult {
    let activity = Arc::new(ActivityLog::new());
    let (sink, records) = noted_with(10, Some(Arc::clone(&activity)))?;
    let github = SecretName::new("github")?;
    records.connection().await;
    records
        .request("POST", "/upload", &BTreeSet::from([github.clone()]), None, None)
        .await;
    FlowRecords::finish(
        Some(&records),
        ProxyOutcome::Completed {
            bytes_client_to_upstream: 512,
            bytes_upstream_to_client: 64,
        },
    );
    assert_eq!(published(&sink)?.len(), 2);
    let summary = activity.summary();
    let seen = summary.destinations.first().ok_or("nothing noted")?;
    assert_eq!((seen.host.as_str(), seen.port), ("api.example.com", 443));
    assert_eq!((seen.connections, seen.requests, seen.bytes_sent), (1, 1, 512));
    assert_eq!(seen.bindings, vec![github]);
    Ok(())
}

#[test]
fn a_flow_with_only_an_activity_log_notes_the_address_it_went_to() -> TestResult {
    let activity = Arc::new(ActivityLog::new());
    let destination = AllowedDestination {
        host: None,
        port: 8443,
        dest_ip: Some("192.0.2.7".parse()?),
        allowed_by: EgressAllowance::AllowAll,
    };
    let records = FlowRecords::new(
        None,
        Some(Arc::clone(&activity)),
        destination.clone(),
        EgressCarriage::Spliced,
    )
    .ok_or("the flow has an activity log")?;
    records.sent(10);
    assert_eq!(activity.summary().destinations[0].host, "192.0.2.7");
    assert!(FlowRecords::new(None, None, destination, EgressCarriage::Spliced).is_none());
    Ok(())
}
