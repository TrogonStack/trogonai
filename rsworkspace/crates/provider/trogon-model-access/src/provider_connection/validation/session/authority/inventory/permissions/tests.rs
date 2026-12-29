#![allow(clippy::unwrap_used)]

use nkeys::KeyPair;

use super::*;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn grants(role: ApprovalRole) -> ApprovalPermissions {
    ApprovalPermissions::for_role(&tenant(), role).unwrap()
}

#[test]
fn roles_use_distinct_inbox_prefixes() {
    let account = tenant();
    let launch = ApprovalPermissions::for_role(&account, ApprovalRole::Launch).unwrap();
    let primary = ApprovalPermissions::for_role(&account, ApprovalRole::Primary).unwrap();
    let reader = ApprovalPermissions::for_role(&account, ApprovalRole::ReadOnly).unwrap();
    assert_eq!(
        launch.inbox_prefix(),
        format!("_INBOX.{}.approvals.launch", account.as_str())
    );
    assert_eq!(
        primary.inbox_prefix(),
        format!("_INBOX.{}.approvals.primary", account.as_str())
    );
    assert_eq!(
        reader.inbox_prefix(),
        format!("_INBOX.{}.approvals.reader", account.as_str())
    );
    assert_ne!(launch.inbox_prefix(), primary.inbox_prefix());
    assert_ne!(launch.inbox_prefix(), reader.inbox_prefix());
    assert_ne!(primary.inbox_prefix(), reader.inbox_prefix());
}

#[test]
fn launch_and_primary_publish_only_their_role_subjects() {
    let account = tenant();
    let launch = ApprovalPermissions::for_role(&account, ApprovalRole::Launch).unwrap();
    let primary = ApprovalPermissions::for_role(&account, ApprovalRole::Primary).unwrap();
    let launch_subject = format!("{}.model-access.approvals.launch.*", account.as_str());
    let primary_subject = format!("{}.model-access.approvals.primary.*", account.as_str());
    assert!(launch.publish_allow().contains(&launch_subject));
    assert!(!launch.publish_allow().contains(&primary_subject));
    assert!(primary.publish_allow().contains(&primary_subject));
    assert!(!primary.publish_allow().contains(&launch_subject));
}

#[test]
fn read_only_cannot_grant_either_role() {
    let reader = grants(ApprovalRole::ReadOnly);
    assert!(
        reader
            .publish_allow()
            .iter()
            .all(|subject| !subject.contains(".model-access.approvals."))
    );
    assert!(
        reader
            .publish_allow()
            .contains(&format!("$JS.API.STREAM.INFO.{APPROVAL_STREAM}"))
    );
    assert!(
        reader
            .publish_allow()
            .contains(&format!("$JS.API.STREAM.MSG.GET.{APPROVAL_STREAM}"))
    );
}

#[test]
fn grants_omit_team_surfaces_and_broad_wildcards() {
    for role in [ApprovalRole::Launch, ApprovalRole::Primary, ApprovalRole::ReadOnly] {
        let grants = grants(role);
        for subject in grants.publish_allow().iter().chain(grants.subscribe_allow()) {
            assert!(!subject.starts_with("$KV.TEAM"));
            assert!(!subject.contains("Team"));
            assert_ne!(subject, ">");
            assert_ne!(subject, "_INBOX.>");
            assert!(!subject.contains("STREAM.CREATE"));
            assert!(!subject.contains("STREAM.UPDATE"));
            assert!(!subject.contains("STREAM.DELETE"));
        }
    }
}
