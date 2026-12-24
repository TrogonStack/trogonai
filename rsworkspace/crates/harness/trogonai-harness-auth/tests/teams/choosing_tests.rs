use std::sync::Arc;

use trogonai_harness_auth::credentials::SelectedCredential;
use trogonai_harness_auth::{
    Session, SessionStore, TeamChangeError, TeamSelection, TeamValidationResult, TeamValidator,
    ValidateAndSelectTeamError, validate_and_select_team,
};
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Clock, PrivateStore, Timer};
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::{Credential, UnixMillis};

use super::named;

fn store(home: &Arc<MemoryPrivateDir>) -> SessionStore {
    let clock = FixedClock::new();
    SessionStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
    )
}

fn session() -> Session {
    Session {
        issuer: trogonai_harness_auth::ISSUER.to_owned(),
        client_id: "client".to_owned(),
        access_token: Credential::new("access").expect("a non-empty token"),
        refresh_token: Credential::new("refresh").expect("a non-empty token"),
        expires_at: UnixMillis::new(1),
        scope: "openid offline_access".to_owned(),
        token_type: "Bearer".to_owned(),
        team_slug: None,
        team_id: None,
    }
}

#[test]
fn a_session_in_no_team_yet_names_none() {
    let selection = TeamSelection::new(session(), named(&["acme", "globex"]));

    assert_eq!(selection.current_team(), None);
    assert_eq!(selection.teams().len(), 2);
}

#[test]
fn the_team_a_session_is_in_is_the_name_a_request_is_addressed_by() {
    let mut in_a_team = session();
    in_a_team.team_id = Some("team_acme".to_owned());
    in_a_team.team_slug = Some("acme".to_owned());
    let selection = TeamSelection::new(in_a_team, named(&["acme"]));

    assert_eq!(selection.current_team(), Some("team_acme"));
}

#[test]
fn choosing_a_team_writes_both_of_its_names_onto_the_stored_session() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    futures_executor::block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");
    let selection = TeamSelection::new(session(), named(&["acme", "globex"]));

    let chosen = futures_executor::block_on(selection.select(&store, 1, &CancelToken::new()))
        .expect("a team that is on the list");

    assert_eq!(chosen.id(), "team_globex");
    assert_eq!(chosen.slug(), "globex");
    let stored = futures_executor::block_on(store.read()).expect("a stored session");
    assert_eq!(stored.team_id.as_deref(), Some("team_globex"));
    assert_eq!(stored.team_slug.as_deref(), Some("globex"));
}

#[test]
fn choosing_a_team_for_a_new_session_sets_both_names_before_the_first_save() {
    let selection = TeamSelection::new(session(), named(&["acme", "globex"]));

    let (session, chosen) = selection.select_for_new_session(1).expect("a team on the list");

    assert_eq!(chosen.id(), "team_globex");
    assert_eq!(chosen.slug(), "globex");
    assert_eq!(session.team_id.as_deref(), Some("team_globex"));
    assert_eq!(session.team_slug.as_deref(), Some("globex"));
}

#[test]
fn a_position_past_the_end_of_the_list_names_no_team() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    futures_executor::block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");
    let selection = TeamSelection::new(session(), named(&["acme"]));

    let refusal = futures_executor::block_on(selection.select(&store, 1, &CancelToken::new()))
        .expect_err("a position off the end");

    assert!(matches!(refusal, TeamChangeError::InvalidSelection));
}

#[test]
fn signing_in_again_while_the_list_is_up_abandons_the_choice() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    let mut signed_in_again = session();
    signed_in_again.access_token = Credential::new("a newer access token").expect("a token");
    futures_executor::block_on(store.save_new(&signed_in_again, &CancelToken::new())).expect("a writable home");
    let selection = TeamSelection::new(session(), named(&["acme"]));

    let refusal = futures_executor::block_on(selection.select(&store, 0, &CancelToken::new()))
        .expect_err("a session that changed");

    assert!(matches!(refusal, TeamChangeError::SessionChanged));
    let stored = futures_executor::block_on(store.read()).expect("a stored session");
    assert_eq!(stored.team_id, None);
}

#[test]
fn a_machine_with_no_session_left_has_no_team_to_be_put_in() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    let selection = TeamSelection::new(session(), named(&["acme"]));

    let refusal = futures_executor::block_on(selection.select(&store, 0, &CancelToken::new()))
        .expect_err("a session that is gone");

    assert!(matches!(refusal, TeamChangeError::SessionChanged));
}

#[test]
fn a_validation_candidate_names_the_proposed_team_without_changing_the_session() {
    let mut in_a_team = session();
    in_a_team.team_id = Some("rust-team-old".to_owned());
    in_a_team.team_slug = Some("old-team".to_owned());
    let selection = TeamSelection::new(in_a_team, named(&["new-team"]));

    let candidate = selection.validation_credential(0).expect("a team on the list");

    assert_eq!(candidate.source, CredentialSource::TrogonaiLogin);
    assert_eq!(candidate.token.expose(), "access");
    assert_eq!(candidate.team_id.as_deref(), Some("team_new-team"));
    assert_eq!(candidate.team_slug.as_deref(), Some("new-team"));
    assert_eq!(selection.current_team(), Some("rust-team-old"));
}

struct RejectingValidator;

impl TeamValidator for RejectingValidator {
    fn validate(&self, _: &SelectedCredential) -> TeamValidationResult {
        TeamValidationResult::Rejected
    }
}

struct AcceptingValidator;

impl TeamValidator for AcceptingValidator {
    fn validate(&self, _: &SelectedCredential) -> TeamValidationResult {
        TeamValidationResult::Accepted
    }
}

#[test]
fn a_rejected_team_is_not_written_onto_the_session() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    futures_executor::block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");
    let mut in_a_team = session();
    in_a_team.team_id = Some("rust-team-old".to_owned());
    in_a_team.team_slug = Some("old-team".to_owned());
    let selection = TeamSelection::new(in_a_team, named(&["new-team"]));

    let refusal = futures_executor::block_on(validate_and_select_team(
        &selection,
        0,
        &RejectingValidator,
        &store,
        &CancelToken::new(),
    ))
    .expect_err("a team the validator refused");

    assert!(matches!(refusal, ValidateAndSelectTeamError::ValidationFailed));
    assert_eq!(selection.current_team(), Some("rust-team-old"));
}

#[test]
fn an_accepted_team_is_written_after_validation() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    futures_executor::block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");
    let selection = TeamSelection::new(session(), named(&["acme", "globex"]));

    let chosen = futures_executor::block_on(validate_and_select_team(
        &selection,
        1,
        &AcceptingValidator,
        &store,
        &CancelToken::new(),
    ))
    .expect("a team the validator accepted");

    assert_eq!(chosen.slug(), "globex");
    let stored = futures_executor::block_on(store.read()).expect("a stored session");
    assert_eq!(stored.team_slug.as_deref(), Some("globex"));
}
