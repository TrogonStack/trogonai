use std::time::{Duration, UNIX_EPOCH};

use serde_json::json;
use trogon_sandbox_contract::{
    AllowRange, EgressAllowance, EgressCarriage, EgressCredential, EgressRecord, LeaseId, PullSecretId,
    RecordedRequest, SecretName,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn connection() -> Result<EgressRecord, Box<dyn std::error::Error>> {
    Ok(EgressRecord {
        lease_id: LeaseId::new("lease-1"),
        host: Some("api.example.com".to_string()),
        port: 443,
        dest_ip: Some("203.0.113.7".parse()?),
        allowed_by: EgressAllowance::DomainRule {
            domain: "*.example.com".parse()?,
        },
        carried: EgressCarriage::Terminated,
        request: None,
        bindings: Vec::new(),
        credential: None,
        dropped_before: 0,
        at: UNIX_EPOCH + Duration::new(10, 5),
    })
}

#[test]
fn a_connection_record_leaves_out_what_it_does_not_have() -> TestResult {
    let wire = json!({
        "lease_id": "lease-1",
        "host": "api.example.com",
        "port": 443,
        "dest_ip": "203.0.113.7",
        "allowed_by": {"kind": "domain_rule", "domain": "*.example.com"},
        "carried": "terminated",
        "at": {"secs_since_epoch": 10, "nanos_since_epoch": 5},
    });
    assert_eq!(serde_json::to_value(connection()?)?, wire);
    assert_eq!(serde_json::from_value::<EgressRecord>(wire)?, connection()?);
    Ok(())
}

#[test]
fn a_request_record_names_its_bindings_and_credential_but_no_value() -> TestResult {
    let record = EgressRecord {
        request: Some(RecordedRequest::new("POST", "/v1/charges?key=abc")),
        bindings: vec![SecretName::new("stripe")?],
        credential: Some(EgressCredential::Transform {
            pull_secret_id: PullSecretId::new("registry-pull"),
        }),
        dropped_before: 3,
        ..connection()?
    };
    let wire = serde_json::to_value(&record)?;
    assert_eq!(
        wire["request"],
        json!({"method": "POST", "target": "/v1/charges?\u{2026}"})
    );
    assert_eq!(wire["bindings"], json!(["stripe"]));
    assert_eq!(
        wire["credential"],
        json!({"kind": "transform", "pull_secret_id": "registry-pull"})
    );
    assert_eq!(wire["dropped_before"], json!(3));
    assert_eq!(serde_json::from_value::<EgressRecord>(wire)?, record);
    assert!(record.carried_credential());
    assert!(!connection()?.carried_credential());
    Ok(())
}

#[test]
fn a_recorded_request_is_cut_on_the_wire_too() -> TestResult {
    let read = serde_json::from_value::<RecordedRequest>(json!({"method": "GET", "target": "/p?token=secret#f"}))?;
    assert_eq!(read.target(), "/p?\u{2026}");
    assert_eq!(read.method(), "GET");
    assert_eq!(RecordedRequest::new("GET", "/p#frag").target(), "/p#\u{2026}");
    assert_eq!(RecordedRequest::new("GET", "/p").target(), "/p");
    Ok(())
}

#[test]
fn every_allowance_has_a_kind() -> TestResult {
    let cases = [
        (EgressAllowance::AllowAll, json!({"kind": "allow_all"})),
        (EgressAllowance::Decider, json!({"kind": "decider"})),
        (
            EgressAllowance::AllowRange {
                range: "10.0.0.0/8".parse::<AllowRange>()?,
            },
            json!({"kind": "allow_range", "range": "10.0.0.0/8"}),
        ),
        (
            EgressAllowance::DomainRule {
                domain: "api.example.com".parse()?,
            },
            json!({"kind": "domain_rule", "domain": "api.example.com"}),
        ),
    ];
    for (allowance, wire) in cases {
        assert_eq!(serde_json::to_value(&allowance)?, wire);
        assert_eq!(serde_json::from_value::<EgressAllowance>(wire)?, allowance);
    }
    assert_eq!(
        serde_json::to_value(EgressCredential::OidcToken)?,
        json!({"kind": "oidc_token"})
    );
    for (carriage, wire) in [
        (EgressCarriage::Spliced, "spliced"),
        (EgressCarriage::Terminated, "terminated"),
        (EgressCarriage::Plain, "plain"),
    ] {
        assert_eq!(serde_json::to_value(carriage)?, json!(wire));
    }
    Ok(())
}
