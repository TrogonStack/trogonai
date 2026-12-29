#![allow(clippy::unwrap_used)]

use nkeys::KeyPair;
use serde_json::Value;
use trogon_model_access::provider_connection::validation::session::{
    APPROVAL_STREAM, ApprovalPermissions, ApprovalRole, approval_stream_config, approval_subjects,
};
use trogon_secrets_client::TenantAccount;

use super::{SessionApprovalConfigError, render};
use crate::cli::SessionApprovalOutput;

fn account() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn json(tenant: &TenantAccount, output: SessionApprovalOutput) -> Value {
    serde_json::from_slice(&render(tenant.as_str(), output).unwrap()).unwrap()
}

#[test]
fn invalid_tenant_fails_closed_without_echoing_input() {
    let user = KeyPair::new_user().public_key();
    for tenant in ["", "not-a-tenant", "secret-value", user.as_str()] {
        let error = render(tenant, SessionApprovalOutput::Stream).unwrap_err();
        assert!(matches!(error, SessionApprovalConfigError::InvalidTenant));
        let message = error.to_string();
        let debug = format!("{error:?}");
        assert_eq!(message, "invalid tenant account");
        assert_eq!(debug, "InvalidTenant");
    }
}

#[test]
fn stream_json_matches_production_builder() {
    let tenant = account();
    let printed = json(&tenant, SessionApprovalOutput::Stream);
    let expected = serde_json::to_value(approval_stream_config(&tenant)).unwrap();
    assert_eq!(printed, expected);
    assert_eq!(printed["name"], APPROVAL_STREAM);
    assert_eq!(
        printed["subjects"],
        Value::Array(vec![Value::String(approval_subjects(&tenant))])
    );
    assert_eq!(printed["storage"], "file");
    assert_eq!(printed["retention"], "limits");
    assert_eq!(printed["discard"], "new");
    assert_eq!(printed["deny_delete"], true);
    assert_eq!(printed["deny_purge"], true);
}

#[test]
fn role_grants_match_production_builders() {
    let tenant = account();
    for (output, role) in [
        (SessionApprovalOutput::Launch, ApprovalRole::Launch),
        (SessionApprovalOutput::Primary, ApprovalRole::Primary),
        (SessionApprovalOutput::Reader, ApprovalRole::ReadOnly),
        (SessionApprovalOutput::Source, ApprovalRole::Source),
        (SessionApprovalOutput::Turn, ApprovalRole::Turn),
        (SessionApprovalOutput::Scheduler, ApprovalRole::Scheduler),
        (SessionApprovalOutput::ExitObserver, ApprovalRole::ExitObserver),
    ] {
        let grants = ApprovalPermissions::for_role(&tenant, role).unwrap();
        let printed = json(&tenant, output);
        assert_eq!(
            printed["publish_allow"],
            serde_json::to_value(grants.publish_allow()).unwrap()
        );
        assert_eq!(
            printed["subscribe_allow"],
            serde_json::to_value(grants.subscribe_allow()).unwrap()
        );
        assert_eq!(printed["custom_inbox_prefix"], grants.inbox_prefix());
        assert_eq!(
            printed["custom_inbox_prefix"],
            format!("_INBOX.{}.approvals.{}", tenant.as_str(), role.as_str())
        );
    }
}

#[test]
fn launch_and_primary_publish_only_their_role_subjects() {
    let tenant = account();
    let launch = json(&tenant, SessionApprovalOutput::Launch);
    let primary = json(&tenant, SessionApprovalOutput::Primary);
    let launch_subject = format!("{}.model-access.approvals.launch.*", tenant.as_str());
    let primary_subject = format!("{}.model-access.approvals.primary.*", tenant.as_str());
    fn publish(value: &Value) -> Vec<&str> {
        value["publish_allow"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
    }
    assert!(publish(&launch).contains(&launch_subject.as_str()));
    assert!(!publish(&launch).contains(&primary_subject.as_str()));
    assert!(publish(&primary).contains(&primary_subject.as_str()));
    assert!(!publish(&primary).contains(&launch_subject.as_str()));
}

#[test]
fn reader_cannot_grant_either_role() {
    let tenant = account();
    let reader = json(&tenant, SessionApprovalOutput::Reader);
    let publish = reader["publish_allow"].as_array().unwrap();
    assert!(
        publish
            .iter()
            .filter_map(Value::as_str)
            .all(|subject| !subject.contains(".model-access.approvals."))
    );
    assert!(
        publish
            .iter()
            .any(|subject| { subject.as_str() == Some(&format!("$JS.API.STREAM.INFO.{APPROVAL_STREAM}")) })
    );
    assert!(
        publish
            .iter()
            .any(|subject| { subject.as_str() == Some(&format!("$JS.API.STREAM.MSG.GET.{APPROVAL_STREAM}")) })
    );
}
