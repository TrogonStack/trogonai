use trogon_decider::Evolve;
use trogon_decider_testing::TestCase;
use trogonai_project_memberships_proto::{state_v1alpha1 as state, v1alpha1};

use crate::*;

fn project() -> ProjectId {
    ProjectId::parse("proj_1").unwrap()
}

fn who(name: &str) -> PrincipalId {
    PrincipalId::parse(name).unwrap()
}

fn wrap(
    payload: impl Into<trogonai_project_memberships_proto::ProjectMembershipEventCase>,
) -> v1alpha1::ProjectMembershipEvent {
    v1alpha1::ProjectMembershipEvent {
        event: Some(payload.into()),
    }
}

fn established(admin: &str) -> v1alpha1::ProjectMembershipEvent {
    wrap(v1alpha1::ProjectMembershipEstablished {
        project_id: project().to_proto().into(),
        administrator: who(admin).to_proto().into(),
    })
}

fn granted(principal: &str, role: ProjectRole) -> v1alpha1::ProjectMembershipEvent {
    wrap(v1alpha1::ProjectRoleGranted {
        project_id: project().to_proto().into(),
        principal_id: who(principal).to_proto().into(),
        role: role.to_proto(),
    })
}

fn revoked(principal: &str) -> v1alpha1::ProjectMembershipEvent {
    wrap(v1alpha1::ProjectRoleRevoked {
        project_id: project().to_proto().into(),
        principal_id: who(principal).to_proto().into(),
    })
}

fn establish(admin: &str) -> EstablishProjectMembership {
    EstablishProjectMembership {
        project_id: project(),
        administrator: who(admin),
    }
}

fn grant(principal: &str, role: ProjectRole, by: &str) -> GrantProjectRole {
    GrantProjectRole {
        project_id: project(),
        principal: who(principal),
        role,
        granted_by: who(by),
    }
}

fn revoke(principal: &str, by: &str) -> RevokeProjectRole {
    RevokeProjectRole {
        project_id: project(),
        principal: who(principal),
        revoked_by: who(by),
    }
}

#[test]
fn establish_seats_the_first_administrator() {
    TestCase::<EstablishProjectMembership>::new()
        .given_no_history()
        .when(establish("alice"))
        .then([established("alice")]);
}

#[test]
fn establish_refuses_a_second_time() {
    TestCase::<EstablishProjectMembership>::new()
        .given([established("alice")])
        .when(establish("bob"))
        .then_error(EstablishProjectMembershipError::AlreadyEstablished { project_id: project() });
}

#[test]
fn an_administrator_grants_administrator() {
    TestCase::<GrantProjectRole>::new()
        .given([established("alice")])
        .when(grant("bob", ProjectRole::Administrator, "alice"))
        .then([granted("bob", ProjectRole::Administrator)]);
}

#[test]
fn an_administrator_grants_member() {
    TestCase::<GrantProjectRole>::new()
        .given([established("alice")])
        .when(grant("bob", ProjectRole::Member, "alice"))
        .then([granted("bob", ProjectRole::Member)]);
}

#[test]
fn grant_before_establishment_is_refused() {
    TestCase::<GrantProjectRole>::new()
        .given_no_history()
        .when(grant("bob", ProjectRole::Member, "alice"))
        .then_error(GrantProjectRoleError::NotEstablished { project_id: project() });
}

#[test]
fn a_member_cannot_grant() {
    TestCase::<GrantProjectRole>::new()
        .given([established("alice"), granted("bob", ProjectRole::Member)])
        .when(grant("carol", ProjectRole::Member, "bob"))
        .then_error(GrantProjectRoleError::NotAdministrator {
            project_id: project(),
            principal: who("bob"),
        });
}

#[test]
fn a_stranger_cannot_grant() {
    TestCase::<GrantProjectRole>::new()
        .given([established("alice")])
        .when(grant("mallory", ProjectRole::Administrator, "mallory"))
        .then_error(GrantProjectRoleError::NotAdministrator {
            project_id: project(),
            principal: who("mallory"),
        });
}

#[test]
fn granting_a_held_role_is_refused() {
    TestCase::<GrantProjectRole>::new()
        .given([established("alice")])
        .when(grant("alice", ProjectRole::Administrator, "alice"))
        .then_error(GrantProjectRoleError::AlreadyHeld {
            project_id: project(),
            principal: who("alice"),
        });
}

#[test]
fn the_last_administrator_cannot_be_demoted() {
    TestCase::<GrantProjectRole>::new()
        .given([established("alice")])
        .when(grant("alice", ProjectRole::Member, "alice"))
        .then_error(GrantProjectRoleError::LastAdministrator { project_id: project() });
}

#[test]
fn one_of_two_administrators_can_be_demoted() {
    TestCase::<GrantProjectRole>::new()
        .given([established("alice"), granted("bob", ProjectRole::Administrator)])
        .when(grant("alice", ProjectRole::Member, "bob"))
        .then([granted("alice", ProjectRole::Member)]);
}

#[test]
fn an_administrator_revokes_a_member() {
    TestCase::<RevokeProjectRole>::new()
        .given([established("alice"), granted("bob", ProjectRole::Member)])
        .when(revoke("bob", "alice"))
        .then([revoked("bob")]);
}

#[test]
fn an_administrator_revokes_another_administrator() {
    TestCase::<RevokeProjectRole>::new()
        .given([established("alice"), granted("bob", ProjectRole::Administrator)])
        .when(revoke("alice", "bob"))
        .then([revoked("alice")]);
}

#[test]
fn revoke_before_establishment_is_refused() {
    TestCase::<RevokeProjectRole>::new()
        .given_no_history()
        .when(revoke("bob", "alice"))
        .then_error(RevokeProjectRoleError::NotEstablished { project_id: project() });
}

#[test]
fn a_member_cannot_revoke() {
    TestCase::<RevokeProjectRole>::new()
        .given([established("alice"), granted("bob", ProjectRole::Member)])
        .when(revoke("alice", "bob"))
        .then_error(RevokeProjectRoleError::NotAdministrator {
            project_id: project(),
            principal: who("bob"),
        });
}

#[test]
fn revoking_a_stranger_is_refused() {
    TestCase::<RevokeProjectRole>::new()
        .given([established("alice")])
        .when(revoke("bob", "alice"))
        .then_error(RevokeProjectRoleError::NotAMember {
            project_id: project(),
            principal: who("bob"),
        });
}

#[test]
fn the_last_administrator_cannot_be_revoked() {
    TestCase::<RevokeProjectRole>::new()
        .given([established("alice"), granted("bob", ProjectRole::Member)])
        .when(revoke("alice", "alice"))
        .then_error(RevokeProjectRoleError::LastAdministrator { project_id: project() });
}

#[test]
fn a_revoked_principal_can_be_granted_again() {
    TestCase::<GrantProjectRole>::new()
        .given([
            established("alice"),
            granted("bob", ProjectRole::Member),
            revoked("bob"),
        ])
        .when(grant("bob", ProjectRole::Member, "alice"))
        .then([granted("bob", ProjectRole::Member)]);
}

#[test]
fn grant_replaces_a_held_role() {
    TestCase::<GrantProjectRole>::new()
        .given([established("alice"), granted("bob", ProjectRole::Member)])
        .when(grant("bob", ProjectRole::Administrator, "alice"))
        .then([granted("bob", ProjectRole::Administrator)]);
}

#[test]
fn state_tracks_roles() {
    let state = ProjectMembershipStateView::default()
        .evolve(&established("alice"))
        .unwrap()
        .evolve(&granted("bob", ProjectRole::Member))
        .unwrap();
    assert_eq!(state.role_of(&who("bob")), Some(ProjectRole::Member));
    assert_eq!(state.administrator_count(), 1);
    let state = state.evolve(&revoked("bob")).unwrap();
    assert_eq!(state.role_of(&who("bob")), None);
}

#[test]
fn evolve_refuses_impossible_histories() {
    let fresh = ProjectMembershipStateView::default();
    assert_eq!(
        fresh.clone().evolve(&revoked("bob")).unwrap_err(),
        EvolveError::NotEstablished
    );
    let state = fresh.evolve(&established("alice")).unwrap();
    assert_eq!(
        state.clone().evolve(&established("bob")).unwrap_err(),
        EvolveError::AlreadyEstablished
    );
    assert_eq!(state.evolve(&revoked("bob")).unwrap_err(), EvolveError::NotAMember);
}

#[test]
fn role_text_is_what_the_bucket_stores() {
    assert_eq!(ProjectRole::Administrator.as_str(), "administrator");
    assert_eq!(ProjectRole::Member.as_str(), "member");
}

#[test]
fn ids_are_bounded() {
    assert!(PrincipalId::parse("").is_err());
    assert!(PrincipalId::parse("a".repeat(129)).is_err());
    assert!(PrincipalId::parse("a\nb").is_err());
}

#[test]
fn reason_codes_are_stable() {
    assert_eq!(
        GrantProjectRoleError::LastAdministrator { project_id: project() }.reason_code(),
        "LAST_ADMINISTRATOR"
    );
}

#[test]
fn restore_rejects_malformed_members_before_authorization() {
    let view = ProjectMembershipStateView::default()
        .evolve(&established("alice"))
        .unwrap();
    let valid = state::ProjectMembershipState::from(view.clone());
    assert_eq!(ProjectMembershipStateView::try_from(valid.clone()).unwrap(), view);
    let mut invalid = valid.clone();
    invalid.members.push(invalid.members[0].clone());
    assert_eq!(
        ProjectMembershipStateView::try_from(invalid),
        Err(EvolveError::DuplicatePrincipal)
    );
    let mut invalid = valid.clone();
    invalid.members[0].role = None;
    assert_eq!(
        ProjectMembershipStateView::try_from(invalid),
        Err(EvolveError::MissingField("role"))
    );
    let mut invalid = valid.clone();
    invalid.members[0].role = Some(v1alpha1::ProjectRole::PROJECT_ROLE_UNSPECIFIED.into());
    assert_eq!(
        ProjectMembershipStateView::try_from(invalid),
        Err(EvolveError::UnknownRole)
    );
    let mut invalid = valid.clone();
    invalid.members[0].principal_id = v1alpha1::PrincipalId::default().into();
    assert!(matches!(
        ProjectMembershipStateView::try_from(invalid),
        Err(EvolveError::InvalidId(_))
    ));
    let mut invalid = valid.clone();
    invalid.project_id = Default::default();
    assert_eq!(
        ProjectMembershipStateView::try_from(invalid),
        Err(EvolveError::NotEstablished)
    );
    let mut invalid = valid;
    invalid.members[0].role = Some(ProjectRole::Member.to_proto());
    assert_eq!(
        ProjectMembershipStateView::try_from(invalid),
        Err(EvolveError::MissingAdministrator)
    );
}

#[test]
fn replay_rejects_invalid_ids_and_loss_of_the_last_administrator() {
    let state = ProjectMembershipStateView::default()
        .evolve(&established("alice"))
        .unwrap();
    assert_eq!(
        state.clone().evolve(&revoked("alice")),
        Err(EvolveError::MissingAdministrator)
    );
    assert_eq!(
        state.clone().evolve(&granted("alice", ProjectRole::Member)),
        Err(EvolveError::MissingAdministrator)
    );
    let invalid = wrap(v1alpha1::ProjectRoleGranted {
        project_id: project().to_proto().into(),
        principal_id: v1alpha1::PrincipalId::default().into(),
        role: ProjectRole::Administrator.to_proto(),
    });
    assert!(matches!(state.evolve(&invalid), Err(EvolveError::InvalidId(_))));
}
