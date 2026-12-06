use super::*;

#[test]
fn a_session_naming_a_team_either_way_is_naming_the_same_team() {
    let team = Team::new("team_abc", "acme", "Acme");

    assert!(team.is_named_by("team_abc"));
    assert!(team.is_named_by("acme"));
    assert!(!team.is_named_by("Acme"));
}

#[test]
fn a_sign_in_nobody_started_is_shown_as_one_that_has_not_started() {
    let snapshot = SignInSnapshot::default();

    assert_eq!(snapshot.state(), SignInState::Idle);
    assert_eq!(snapshot.verification_uri(), "");
    assert_eq!(snapshot.verification_uri_complete(), None);
}

#[test]
fn a_sign_in_in_flight_offers_both_the_plain_address_and_the_one_with_the_code() {
    let snapshot = SignInSnapshot::polling("https://vercel.com/device", "ABCD-1234")
        .with_complete_uri("https://vercel.com/device?code=ABCD-1234");

    assert_eq!(snapshot.state(), SignInState::Polling);
    assert_eq!(snapshot.user_code(), "ABCD-1234");
    assert_eq!(
        snapshot.verification_uri_complete(),
        Some("https://vercel.com/device?code=ABCD-1234")
    );
}
