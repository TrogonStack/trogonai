use trogon_identity_types::SubjectPrincipal;

use super::super::parse_assignment;
use super::{SessionApprovalError, TenantAccount, hex32, json, principal, service_principal, tenant, worker_input};

fn executor() -> serde_json::Value {
    json!({"kind": "service", "id": "executor"})
}

fn source(grant_id: &str, caller: serde_json::Value) -> serde_json::Value {
    json!({
        "grant_id": grant_id,
        "caller": caller,
        "plan_digest": hex32(9)
    })
}

fn assignment(tenant: &TenantAccount) -> serde_json::Value {
    let mut record = worker_input(tenant);
    record["executor"] = executor();
    record["outcome_writer"] = service_principal();
    record["sources"] = json!({
        "executor": source("grant-executor", executor()),
        "reader": source("grant-reader", principal()),
        "outcome_writer": source("grant-writer", service_principal())
    });
    record
}

fn parse(record: &serde_json::Value, tenant: &TenantAccount) -> Result<(), SessionApprovalError> {
    parse_assignment(&serde_json::to_vec(record).unwrap(), tenant).map(|_| ())
}

#[test]
fn assignment_binds_executor_scope_and_returns_outcome_writer() {
    let account = tenant();
    let (pins, outcome) = parse_assignment(&serde_json::to_vec(&assignment(&account)).unwrap(), &account).unwrap();
    assert_eq!(
        pins.scope.caller,
        SubjectPrincipal::from_tokens("service", "executor").unwrap()
    );
    assert_eq!(pins.scope.tenant.as_str(), account.as_str());
    assert_eq!(pins.scope.key.session_id(), "session");
    assert_eq!(pins.launch.attempt, pins.access.attempt);
    assert_eq!(pins.sources[0].caller, pins.scope.caller);
    assert_eq!(pins.sources[1].caller, pins.access.reader);
    assert_eq!(pins.sources[2].caller, outcome);
    assert_eq!(outcome, SubjectPrincipal::from_tokens("service", "writer").unwrap());
}

#[test]
fn named_source_caller_and_digest_must_match_pinned_principals() {
    let account = tenant();
    let mut record = assignment(&account);
    record["sources"]["executor"]["caller"] = service_principal();
    record["sources"]["outcome_writer"]["caller"] = executor();
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    record = assignment(&account);
    record["sources"]["reader"]["plan_digest"] = json!(hex32(8));
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));
}

#[test]
fn rejects_same_services_wrong_kinds_and_duplicate_grants() {
    let account = tenant();
    let mut record = assignment(&account);
    record["outcome_writer"] = executor();
    record["sources"]["outcome_writer"]["caller"] = executor();
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    record = assignment(&account);
    record["executor"] = json!({"kind":"person","id":"executor"});
    record["sources"]["executor"]["caller"] = json!({"kind":"person","id":"executor"});
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    record = assignment(&account);
    record["outcome_writer"] = json!({"kind":"person","id":"writer"});
    record["sources"]["outcome_writer"]["caller"] = json!({"kind":"person","id":"writer"});
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    record = assignment(&account);
    record["primary"]["reader"] = json!({"kind":"service","id":"reader"});
    record["sources"]["reader"]["caller"] = json!({"kind":"service","id":"reader"});
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    record = assignment(&account);
    record["sources"]["reader"]["grant_id"] = json!("grant-executor");
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));
}

#[test]
fn rejects_cross_tenant_attempt_unknown_repeated_and_positional() {
    let other = tenant();
    let account = tenant();
    let mut record = assignment(&account);
    assert!(matches!(
        parse(&record, &other),
        Err(SessionApprovalError::InvalidInput)
    ));

    record["primary"]["attempt"] = json!("attempt-2");
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    record = assignment(&account);
    record["extra"] = json!("unexpected");
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    let valid = serde_json::to_string(&assignment(&account)).unwrap();
    let duplicate = valid.replacen(
        r#""session_id":"session""#,
        r#""session_id":"session","session_id":"other""#,
        1,
    );
    assert!(matches!(
        parse_assignment(duplicate.as_bytes(), &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    let positional = valid.replace(&executor().to_string(), r#"["service","executor"]"#);
    assert!(matches!(
        parse_assignment(positional.as_bytes(), &account),
        Err(SessionApprovalError::InvalidInput)
    ));
}
