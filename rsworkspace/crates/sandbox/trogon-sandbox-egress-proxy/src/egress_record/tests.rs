use std::collections::BTreeSet;
use std::time::Duration;

use trogon_sandbox_contract::{EgressAllowance, EgressCarriage, EgressCredential, SecretName};

use super::*;
use crate::violation::tests::CollectingSink;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn published(sink: &CollectingSink) -> Result<Vec<(String, EgressRecord)>, serde_json::Error> {
    sink.taken()
        .into_iter()
        .map(|(subject, payload)| Ok((subject, serde_json::from_slice(&payload)?)))
        .collect()
}

fn records_with(limit: u32) -> (Arc<CollectingSink>, FlowRecords) {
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
    (
        sink,
        FlowRecords::new(recorder, destination, EgressCarriage::Terminated),
    )
}

#[tokio::test]
async fn records_go_on_their_own_subject() -> TestResult {
    let (sink, records) = records_with(10);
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
    let (sink, records) = records_with(1);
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
    let (sink, records) = records_with(10);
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
    let (sink, records) = records_with(0);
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
