use super::*;

#[test]
fn a_cell_holding_no_credential_yet_answers_the_seam_with_none() {
    let cell = ResolvedCredential::unresolved();

    assert!(cell.credential().is_none());
    assert!(cell.gateway_team().is_none());
}

#[test]
fn resolving_a_credential_reaches_every_clone_of_the_cell() {
    let cell = ResolvedCredential::unresolved();
    let shared = cell.clone();

    cell.resolve(Credential::new("rust-fixture-key").expect("non-empty credential"), None);

    assert!(shared.credential().is_some());
}

#[test]
fn resolving_again_replaces_the_credential_rather_than_keeping_the_first() {
    let cell = ResolvedCredential::unresolved();
    cell.resolve(Credential::new("first-key").expect("non-empty credential"), None);

    cell.resolve(Credential::new("second-key").expect("non-empty credential"), None);

    assert_eq!(cell.credential().expect("resolved").expose(), "second-key");
}

#[test]
fn host_managed_authority_has_no_guest_visible_credential() {
    let cell = ResolvedCredential::unresolved();

    cell.resolve_host_managed();

    assert_eq!(cell.authorization(), Some(GatewayAuthorization::HostManaged));
    assert!(cell.credential().is_none());
    assert!(cell.gateway_team().is_none());
}

/// The team a login resolves with travels with its credential, because a
/// gateway turn that carries the token without the team is refused.
#[test]
fn the_team_a_credential_bills_to_reaches_every_clone_of_the_cell() {
    let cell = ResolvedCredential::unresolved();
    let shared = cell.clone();

    cell.resolve(
        Credential::new("login-token").expect("non-empty credential"),
        Some("rust-fixture-team".to_owned()),
    );

    assert_eq!(shared.gateway_team().as_deref(), Some("rust-fixture-team"));

    cell.resolve(Credential::new("api-key").expect("non-empty credential"), None);

    assert_eq!(shared.gateway_team(), None);
}
