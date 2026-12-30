use trogon_identity_types::SubjectPrincipal;

use super::super::parse_handoff;
use super::{SessionApprovalError, TenantAccount, hex32, json, principal, tenant, worker_input};

fn service(id: &str) -> serde_json::Value {
    json!({"kind": "service", "id": id})
}

fn source(grant_id: &str, caller: serde_json::Value) -> serde_json::Value {
    json!({
        "grant_id": grant_id,
        "caller": caller,
        "plan_digest": hex32(9)
    })
}

fn assignment(tenant: &TenantAccount, session_id: &str, executor_id: &str, writer_id: &str) -> serde_json::Value {
    let mut record = worker_input(tenant);
    record["session_id"] = json!(session_id);
    record["executor"] = service(executor_id);
    record["outcome_writer"] = service(writer_id);
    record["sources"] = json!({
        "executor": source(&format!("grant-executor-{session_id}"), service(executor_id)),
        "reader": source(&format!("grant-reader-{session_id}"), principal()),
        "outcome_writer": source(&format!("grant-writer-{session_id}"), service(writer_id))
    });
    record
}

fn handoff(tenant: &TenantAccount) -> serde_json::Value {
    json!({
        "sender": assignment(tenant, "sender-session", "sender-executor", "sender-writer"),
        "recipient": assignment(tenant, "recipient-session", "recipient-executor", "recipient-writer")
    })
}

fn parse(record: &serde_json::Value, tenant: &TenantAccount) -> Result<(), SessionApprovalError> {
    parse_handoff(&serde_json::to_vec(record).unwrap(), tenant).map(|_| ())
}

#[test]
fn handoff_binds_distinct_sessions_and_returns_both_outcome_writers() {
    let account = tenant();
    let (sender, recipient) = parse_handoff(&serde_json::to_vec(&handoff(&account)).unwrap(), &account).unwrap();
    assert_eq!(sender.0.scope.key.session_id(), "sender-session");
    assert_eq!(recipient.0.scope.key.session_id(), "recipient-session");
    assert_ne!(sender.0.scope.key, recipient.0.scope.key);
    assert_eq!(
        sender.1,
        SubjectPrincipal::from_tokens("service", "sender-writer").unwrap()
    );
    assert_eq!(
        recipient.1,
        SubjectPrincipal::from_tokens("service", "recipient-writer").unwrap()
    );
}

#[test]
fn rejects_same_session_key_wrong_tenant_unknown_and_duplicates() {
    let other = tenant();
    let account = tenant();
    let mut record = handoff(&account);
    assert!(matches!(
        parse(&record, &other),
        Err(SessionApprovalError::InvalidInput)
    ));

    record["sender"]["session_id"] = json!("shared-session");
    record["recipient"]["session_id"] = json!("shared-session");
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    record = handoff(&account);
    record["extra"] = json!("unexpected");
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    record = handoff(&account);
    record["sender"]["extra"] = json!("unexpected");
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    let valid = serde_json::to_string(&handoff(&account)).unwrap();
    let duplicate = valid.replacen(r#""sender":"#, r#""sender":null,"sender":"#, 1);
    assert!(matches!(
        parse_handoff(duplicate.as_bytes(), &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    let nested = valid.replacen(
        r#""session_id":"sender-session""#,
        r#""session_id":"sender-session","session_id":"other""#,
        1,
    );
    assert!(matches!(
        parse_handoff(nested.as_bytes(), &account),
        Err(SessionApprovalError::InvalidInput)
    ));
}

#[test]
fn rejects_assignment_validation_failures_on_either_side() {
    let account = tenant();
    let mut record = handoff(&account);
    record["recipient"]["outcome_writer"] = service("recipient-executor");
    record["recipient"]["sources"]["outcome_writer"]["caller"] = service("recipient-executor");
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    record = handoff(&account);
    record["sender"]["sources"]["reader"]["grant_id"] = json!("grant-executor-sender-session");
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));

    record = handoff(&account);
    record["sender"]["primary"]["attempt"] = json!("attempt-2");
    assert!(matches!(
        parse(&record, &account),
        Err(SessionApprovalError::InvalidInput)
    ));
}
