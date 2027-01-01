use super::*;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

fn connection_parent(project: &str) -> AdminParent {
    AdminParent::Connection(types::ProjectResourceParent {
        project_id: ProjectId {
            value: project.to_owned(),
        }
        .into(),
    })
}

fn tenant_context(tenant: &str, principal: &str) -> AdminContext {
    AdminContext {
        namespace: AdminNamespace::Tenant(tenant.to_owned()),
        principal: principal.to_owned(),
    }
}

fn reader(entries: &[(&str, &str, ProjectRole)]) -> KvProjectRoleReader {
    let roles = entries
        .iter()
        .map(|(project, principal, role)| (membership_key_for(project, principal), *role))
        .collect();
    KvProjectRoleReader::with_snapshot(roles, Some(Instant::now()), Duration::from_secs(60))
}

fn admin(tenant: &str, project: &str) -> AuthorityGrant {
    AuthorityGrant::ProjectAdmin {
        tenant: tenant.to_owned(),
        project: project.to_owned(),
    }
}

fn access(tenant: &str, project: &str) -> AuthorityGrant {
    AuthorityGrant::ProjectAccess {
        tenant: tenant.to_owned(),
        project: project.to_owned(),
    }
}

#[test]
fn administrator_gets_admin_and_access_and_member_only_access() {
    assert_eq!(
        grants_for_role(ProjectRole::Administrator, "t", "p"),
        BTreeSet::from([admin("t", "p"), access("t", "p")])
    );
    assert_eq!(
        grants_for_role(ProjectRole::Member, "t", "p"),
        BTreeSet::from([access("t", "p")])
    );
}

#[test]
fn no_role_grants_platform_authority() {
    for role in [ProjectRole::Administrator, ProjectRole::Member] {
        let grants = grants_for_role(role, "t", "p");
        assert!(!grants.contains(&AuthorityGrant::PlatformOperator));
        assert!(!grants.contains(&AuthorityGrant::CatalogMaintainer));
    }
}

#[test]
fn grants_are_scoped_to_the_parent_project_and_the_caller_tenant() {
    let reader = reader(&[
        ("p1", "alice", ProjectRole::Administrator),
        ("p2", "bob", ProjectRole::Member),
    ]);
    let alice = tenant_context("t1", "alice");
    let grants = reader
        .grants(&alice, AdminAction::ReadConnection, &connection_parent("p1"))
        .unwrap();
    assert_eq!(grants, BTreeSet::from([admin("t1", "p1"), access("t1", "p1")]));
    assert!(
        reader
            .grants(&alice, AdminAction::ReadConnection, &connection_parent("p2"))
            .unwrap()
            .is_empty()
    );
    let bob = tenant_context("t2", "bob");
    assert_eq!(
        reader
            .grants(&bob, AdminAction::DisconnectConnection, &connection_parent("p2"))
            .unwrap(),
        BTreeSet::from([access("t2", "p2")])
    );
}

#[test]
fn a_missing_membership_is_no_grant() {
    let reader = reader(&[("p1", "alice", ProjectRole::Administrator)]);
    let carol = tenant_context("t1", "carol");
    assert!(
        reader
            .grants(&carol, AdminAction::ReadConnection, &connection_parent("p1"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn an_action_the_parent_does_not_allow_is_no_grant() {
    let reader = reader(&[("p1", "alice", ProjectRole::Administrator)]);
    let alice = tenant_context("t1", "alice");
    assert!(
        reader
            .grants(&alice, AdminAction::PublishRelease, &connection_parent("p1"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_platform_namespace_is_no_grant() {
    let reader = reader(&[("p1", "alice", ProjectRole::Administrator)]);
    let platform = AdminContext {
        namespace: AdminNamespace::Platform,
        principal: "alice".to_owned(),
    };
    assert!(
        reader
            .grants(&platform, AdminAction::ReadConnection, &connection_parent("p1"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_snapshot_that_was_never_loaded_or_is_too_old_is_unavailable() {
    let alice = tenant_context("t1", "alice");
    let parent = connection_parent("p1");
    let never = KvProjectRoleReader::with_snapshot(HashMap::new(), None, Duration::from_secs(5));
    assert_eq!(
        never.grants(&alice, AdminAction::ReadConnection, &parent),
        Err(AuthorityError::Unavailable)
    );
    let old = Instant::now().checked_sub(Duration::from_secs(10)).expect("uptime");
    let stale = KvProjectRoleReader::with_snapshot(
        HashMap::from([(membership_key_for("p1", "alice"), ProjectRole::Administrator)]),
        Some(old),
        Duration::from_secs(5),
    );
    assert_eq!(
        stale.grants(&alice, AdminAction::ReadConnection, &parent),
        Err(AuthorityError::Unavailable)
    );
}

#[test]
fn refresh_configuration_is_validated() {
    let second = Duration::from_secs(1);
    assert_eq!(
        ProjectRoleRefresh::new(Duration::ZERO, second),
        Err(ProjectRoleConfigError::ZeroInterval)
    );
    assert_eq!(
        ProjectRoleRefresh::new(second, second),
        Err(ProjectRoleConfigError::MaxAgeTooShort)
    );
    assert!(ProjectRoleRefresh::new(second, second * 2).is_ok());
}
