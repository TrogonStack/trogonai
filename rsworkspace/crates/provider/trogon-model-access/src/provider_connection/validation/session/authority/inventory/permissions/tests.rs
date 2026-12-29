#![allow(clippy::unwrap_used)]

use nkeys::KeyPair;

use super::*;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn grants(role: ApprovalRole) -> ApprovalPermissions {
    ApprovalPermissions::for_role(&tenant(), role).unwrap()
}

const PUBLISHERS: [ApprovalRole; 6] = [
    ApprovalRole::Launch,
    ApprovalRole::Primary,
    ApprovalRole::Source,
    ApprovalRole::Turn,
    ApprovalRole::Scheduler,
    ApprovalRole::ExitObserver,
];

#[test]
fn roles_use_distinct_inbox_prefixes() {
    let account = tenant();
    let launch = ApprovalPermissions::for_role(&account, ApprovalRole::Launch).unwrap();
    let primary = ApprovalPermissions::for_role(&account, ApprovalRole::Primary).unwrap();
    let source = ApprovalPermissions::for_role(&account, ApprovalRole::Source).unwrap();
    let turn = ApprovalPermissions::for_role(&account, ApprovalRole::Turn).unwrap();
    let scheduler = ApprovalPermissions::for_role(&account, ApprovalRole::Scheduler).unwrap();
    let exit = ApprovalPermissions::for_role(&account, ApprovalRole::ExitObserver).unwrap();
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
        source.inbox_prefix(),
        format!("_INBOX.{}.approvals.source", account.as_str())
    );
    assert_eq!(
        turn.inbox_prefix(),
        format!("_INBOX.{}.approvals.turn", account.as_str())
    );
    assert_eq!(
        scheduler.inbox_prefix(),
        format!("_INBOX.{}.approvals.scheduler", account.as_str())
    );
    assert_eq!(
        exit.inbox_prefix(),
        format!("_INBOX.{}.approvals.exit-observer", account.as_str())
    );
    assert_eq!(
        reader.inbox_prefix(),
        format!("_INBOX.{}.approvals.reader", account.as_str())
    );
    let prefixes = [
        launch.inbox_prefix(),
        primary.inbox_prefix(),
        source.inbox_prefix(),
        turn.inbox_prefix(),
        scheduler.inbox_prefix(),
        exit.inbox_prefix(),
        reader.inbox_prefix(),
    ];
    for (index, left) in prefixes.iter().enumerate() {
        for right in &prefixes[index + 1..] {
            assert_ne!(left, right);
        }
    }
}

#[test]
fn publishers_publish_only_their_role_subjects() {
    let account = tenant();
    let subjects: Vec<_> = PUBLISHERS
        .iter()
        .map(|role| {
            (
                *role,
                format!("{}.model-access.approvals.{}.*", account.as_str(), role.as_str()),
            )
        })
        .collect();
    for (role, own) in &subjects {
        let grants = ApprovalPermissions::for_role(&account, *role).unwrap();
        assert!(grants.publish_allow().contains(own));
        for (other_role, other) in &subjects {
            if other_role != role {
                assert!(!grants.publish_allow().contains(other));
            }
        }
    }
}

#[test]
fn read_only_cannot_grant_any_publisher_role() {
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
    for role in [
        ApprovalRole::Launch,
        ApprovalRole::Primary,
        ApprovalRole::Source,
        ApprovalRole::Turn,
        ApprovalRole::Scheduler,
        ApprovalRole::ExitObserver,
        ApprovalRole::ReadOnly,
    ] {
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
