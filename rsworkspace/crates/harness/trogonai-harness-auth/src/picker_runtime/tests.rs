use async_trait::async_trait;
use futures_executor::block_on;

use std::sync::Arc;

use trogonai_harness_host::CancelToken;
use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::{Credential, UnixMillis};

use crate::credentials::{CredentialError, SelectedCredential};
use crate::runtime::CredentialDirectory;
use crate::session::Session;
use crate::sign_in::Team;

use super::*;

/// A machine holding whichever credentials a test says it holds.
#[derive(Debug)]
struct Machine(Vec<CredentialSource>);

#[async_trait]
impl CredentialDirectory for Machine {
    async fn source_exists(&self, source: CredentialSource) -> bool {
        self.0.contains(&source)
    }

    async fn load_source(
        &self,
        _source: CredentialSource,
        _cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        Ok(None)
    }
}

fn session_running_on(source: CredentialSource) -> AuthRuntime {
    let mut runtime = AuthRuntime::new();
    runtime.adopt(SelectedCredential::new(
        Credential::new("token").expect("a non-empty credential"),
        source,
    ));
    runtime
}

fn signed_in_machine() -> AuthRuntime {
    let mut runtime = session_running_on(CredentialSource::TrogonaiLogin);
    block_on(runtime.refresh_source_inventory(&Machine(vec![CredentialSource::TrogonaiLogin])));
    runtime
}

fn teams_of(current: Option<&str>, teams: &[(&str, &str)]) -> TeamSelection {
    let session = Session {
        issuer: "https://issuer.example".to_owned(),
        client_id: "trogonai".to_owned(),
        access_token: Credential::new("access").expect("a non-empty credential"),
        refresh_token: Credential::new("refresh").expect("a non-empty credential"),
        expires_at: UnixMillis::new(1_700_000_000_000),
        scope: "openid".to_owned(),
        token_type: "Bearer".to_owned(),
        team_slug: None,
        team_id: current.map(str::to_owned),
    };
    let teams = teams
        .iter()
        .map(|(slug, name)| Team::new(format!("team_{slug}"), *slug, *name))
        .collect();
    TeamSelection::new(session, teams)
}

/// Opens a sign-in the way the shell does: the screen first, then the
/// code once the issuer has answered.
fn open_prepared_sign_in(picker: &mut PickerRuntime, prepared: PreparedLogin, parent: PickerParent) {
    picker.open_sign_in_starting("Test", parent);
    assert!(picker.attach_prepared_sign_in(prepared));
}

#[test]
fn a_screen_nobody_opened_shows_nothing_and_takes_no_keys() {
    let session = AuthRuntime::new();
    let mut picker = PickerRuntime::new();

    assert!(!picker.view(&session).active);
    assert!(!picker.move_selection(&session, PickerMove::Next));
    assert!(!picker.back());
    assert_eq!(picker.take_choice(&session), None);
}

#[test]
fn opening_the_screen_starts_on_its_first_row() {
    let session = signed_in_machine();
    let mut picker = PickerRuntime::new();
    picker.open(&session);

    let view = picker.view(&session);
    assert!(view.active);
    assert_eq!(view.selected_index(), 0);
    assert!(!view.include_skip);
}

#[test]
fn the_first_run_offers_a_way_past_the_screen() {
    let session = AuthRuntime::new();
    let mut picker = PickerRuntime::new();
    picker.open_onboarding(&session);

    assert!(picker.view(&session).include_skip);
}

#[test]
fn moving_off_either_end_of_the_list_wraps_to_the_other() {
    let session = signed_in_machine();
    let mut picker = PickerRuntime::new();
    picker.open(&session);
    let last = picker.view(&session).choice_count() - 1;

    assert!(picker.move_selection(&session, PickerMove::Previous));
    assert_eq!(picker.view(&session).selected_index(), last);
    assert!(picker.move_selection(&session, PickerMove::Next));
    assert_eq!(picker.view(&session).selected_index(), 0);
}

#[test]
fn a_row_that_cannot_be_taken_is_not_taken_by_pressing_enter_on_it() {
    let session = session_running_on(CredentialSource::StoredKey);
    let mut picker = PickerRuntime::new();
    picker.open(&session);
    picker.selection = Some(Choice::Action(AcquisitionAction::ChangeTeam));

    assert!(!session.trogonai_login_session_available());
    assert_eq!(picker.take_choice(&session), None);
    assert!(picker.view(&session).active);
}

#[test]
fn choosing_a_sign_in_from_connections_closes_the_screen() {
    let session = signed_in_machine();
    let mut picker = PickerRuntime::new();
    picker.open(&session);
    picker.open_connections(&session);
    picker.selection = Some(Choice::Action(AcquisitionAction::Login));

    assert_eq!(
        picker.take_choice(&session),
        Some(Choice::Action(AcquisitionAction::Login))
    );
    assert!(!picker.view(&session).active);
}

#[test]
fn asking_to_switch_credential_opens_that_list_rather_than_answering() {
    let session = signed_in_machine();
    let mut picker = PickerRuntime::new();
    picker.open(&session);
    picker.selection = Some(Choice::Action(AcquisitionAction::SwitchCredential));

    assert_eq!(picker.take_choice(&session), None);
    let view = picker.view(&session);
    assert!(view.active);
    assert_eq!(view.stage, PickerStage::SwitchCredential);
    assert_eq!(
        view.selected_choice,
        Some(Choice::Source(CredentialSource::TrogonaiLogin))
    );
}

#[test]
fn backing_out_of_a_stage_returns_to_the_row_that_opened_it() {
    let session = signed_in_machine();
    let mut picker = PickerRuntime::new();
    picker.open(&session);
    picker.open_switch_credential(&session);

    assert!(picker.back());
    let view = picker.view(&session);
    assert!(view.active);
    assert_eq!(view.stage, PickerStage::Root);
    assert_eq!(
        view.selected_choice,
        Some(Choice::Action(AcquisitionAction::SwitchCredential))
    );
}

#[test]
fn backing_out_of_the_root_closes_the_screen() {
    let session = signed_in_machine();
    let mut picker = PickerRuntime::new();
    picker.open(&session);

    assert!(picker.back());
    assert!(!picker.view(&session).active);
}

#[test]
fn a_stage_opened_from_somewhere_else_closes_rather_than_falling_into_a_screen() {
    let session = AuthRuntime::new();
    let mut picker = PickerRuntime::new();
    picker.open_api_key(PickerParent::Elsewhere);

    assert!(picker.back());
    assert!(!picker.view(&session).active);
}

#[test]
fn the_team_list_opens_on_the_team_the_session_is_already_in() {
    let session = signed_in_machine();
    let mut picker = PickerRuntime::new();
    picker.open(&session);
    picker.open_team_picker(&session, teams_of(Some("team_b"), &[("a", "A"), ("b", "B")]));

    assert!(picker.team_picker_active());
    assert_eq!(picker.view(&session).selected_choice, Some(Choice::Team(1)));
}

#[test]
fn narrowing_the_team_list_moves_the_highlight_onto_what_is_left() {
    let session = signed_in_machine();
    let mut picker = PickerRuntime::new();
    picker.open(&session);
    picker.open_team_picker(&session, teams_of(Some("team_a"), &[("a", "A"), ("b", "B")]));

    assert!(picker.type_team_query(&session, b'b'));
    assert_eq!(picker.view(&session).selected_choice, Some(Choice::Team(1)));
    assert!(picker.delete_team_query(&session));
    assert_eq!(picker.view(&session).selected_choice, Some(Choice::Team(0)));
}

#[test]
fn a_key_the_team_query_is_not_typed_out_of_is_left_for_the_list_behind_it() {
    let session = signed_in_machine();
    let mut picker = PickerRuntime::new();
    picker.open(&session);
    picker.open_team_picker(&session, teams_of(None, &[("a", "A")]));

    assert!(!picker.type_team_query(&session, b'\r'));
    assert!(!picker.type_team_query(&session, 0x1b));
    assert!(picker.type_team_query(&session, b'a'));
}

#[test]
fn leaving_the_team_list_forgets_the_teams_and_what_was_typed() {
    let session = signed_in_machine();
    let mut picker = PickerRuntime::new();
    picker.open(&session);
    picker.open_team_picker(&session, teams_of(None, &[("a", "A")]));
    assert!(picker.type_team_query(&session, b'a'));

    assert!(picker.back());
    assert_eq!(picker.team_selection(), None);
    let view = picker.view(&session);
    assert_eq!(view.team_query, "");
    assert!(view.teams.is_empty());
}

#[test]
fn a_sign_in_shows_the_address_with_the_code_already_in_it() {
    let session = AuthRuntime::new();
    let mut picker = PickerRuntime::new();
    open_prepared_sign_in(
        &mut picker,
        PreparedLogin::for_tests(Some("https://issuer.example/activate?code=ABCD-EFGH")),
        PickerParent::Root,
    );

    assert!(picker.sign_in_entry_active());
    assert_eq!(
        picker.sign_in_browser_url(),
        Some("https://issuer.example/activate?code=ABCD-EFGH")
    );
    assert_eq!(picker.view(&session).sign_in.user_code(), "ABCD-EFGH");
    assert_eq!(picker.take_choice(&session), None);
}

#[test]
fn backing_out_of_a_sign_in_returns_to_the_row_that_started_it() {
    let session = AuthRuntime::new();
    let mut picker = PickerRuntime::new();
    picker.open(&session);
    open_prepared_sign_in(&mut picker, PreparedLogin::for_tests(None), PickerParent::Root);

    assert!(picker.back());
    assert!(picker.sign_in_browser_url().is_none());
    let view = picker.view(&session);
    assert!(view.active);
    assert_eq!(view.selected_choice, Some(Choice::Action(AcquisitionAction::Login)));
}

#[test]
fn a_typed_key_leaves_by_its_own_door_and_not_by_pressing_enter() {
    let mut session = AuthRuntime::new();
    session.skip_onboarding();
    let mut picker = PickerRuntime::new();
    picker.open_api_key(PickerParent::Root);

    assert!(picker.type_api_key(b's'));
    assert!(picker.type_api_key(b'k'));
    assert_eq!(picker.view(&session).api_key_mask_count, 2);
    assert_eq!(picker.take_choice(&session), None);

    let key = picker.take_api_key().expect("the typed key");
    assert_eq!(key.expose(), b"sk");
    let view = picker.view(&session);
    assert!(view.active);
    assert_eq!(view.stage, PickerStage::Root);
    assert_eq!(view.api_key_mask_count, 0);
}

#[test]
fn a_field_nothing_was_typed_into_hands_nothing_over_and_stays_put() {
    let mut picker = PickerRuntime::new();
    picker.open_api_key(PickerParent::Root);

    assert!(picker.take_api_key().is_none());
    assert!(picker.api_key_entry_active());
    assert!(picker.delete_api_key());
}

#[test]
fn backing_out_of_a_key_field_records_that_a_typed_key_went_away() {
    let sink = Arc::new(CapturingTraceSink::new());
    let mut picker = PickerRuntime::new().with_tracer(Tracer::disabled().with_sink(sink.clone()));
    picker.open_api_key(PickerParent::Root);
    assert!(picker.type_api_key(b'x'));

    assert!(picker.back());
    let written = sink.written();
    assert!(written.contains("reason=cancel"), "{written}");
    assert!(written.contains("bytes=1"), "{written}");
}

#[test]
fn manual_code_capability_starts_collapsed() {
    let session = AuthRuntime::new();
    let mut picker = PickerRuntime::new();
    open_prepared_sign_in(
        &mut picker,
        PreparedLogin::for_tests(None).with_manual_code(),
        PickerParent::Root,
    );

    assert!(picker.view(&session).sign_in.accepts_manual_code());
    assert!(!picker.sign_in_code_entry_active());
}

#[test]
fn manual_code_visibility_preserves_a_draft_across_tab_toggles_and_clears_it_on_exit() {
    let session = AuthRuntime::new();
    let mut picker = PickerRuntime::new();
    open_prepared_sign_in(
        &mut picker,
        PreparedLogin::for_tests(None).with_manual_code(),
        PickerParent::Root,
    );

    assert!(picker.toggle_sign_in_code_entry());
    assert!(picker.sign_in_code_entry_active());
    for byte in b"draft-code" {
        assert!(picker.append_sign_in_code_byte(*byte));
    }
    assert_eq!(picker.view(&session).sign_in_code_mask_count, 10);

    assert!(picker.toggle_sign_in_code_entry());
    assert!(!picker.sign_in_code_entry_active());
    assert!(!picker.view(&session).sign_in_code_visible);
    assert_eq!(picker.view(&session).sign_in_code_mask_count, 10);

    assert!(picker.toggle_sign_in_code_entry());
    assert!(picker.sign_in_code_entry_active());
    assert!(picker.back());
    assert!(!picker.view(&session).sign_in_code_visible);
    assert_eq!(picker.view(&session).sign_in_code_mask_count, 0);
}

#[test]
fn manual_code_visibility_cannot_toggle_without_provider_capability() {
    let session = AuthRuntime::new();
    let mut picker = PickerRuntime::new();
    open_prepared_sign_in(&mut picker, PreparedLogin::for_tests(None), PickerParent::Root);

    assert!(!picker.toggle_sign_in_code_entry());
    assert!(!picker.view(&session).sign_in_code_visible);
    assert!(!picker.sign_in_code_entry_active());
}

#[test]
fn a_starting_sign_in_screen_shows_the_provider_until_the_browser_address_arrives() {
    let session = AuthRuntime::new();
    let mut picker = PickerRuntime::new();

    picker.open_sign_in_starting("Codex", PickerParent::Elsewhere);

    let starting = picker.view(&session).sign_in;
    assert_eq!(starting.state(), crate::sign_in::SignInState::Idle);
    assert_eq!(starting.provider_label(), "Codex");
    assert_eq!(picker.sign_in_browser_url(), None);

    assert!(picker.show_browser_sign_in("Codex", "https://auth.test/authorize"));

    let waiting = picker.view(&session).sign_in;
    assert_eq!(waiting.state(), crate::sign_in::SignInState::Polling);
    assert_eq!(picker.sign_in_browser_url(), Some("https://auth.test/authorize"));

    picker.back();
    assert!(!picker.show_browser_sign_in("Codex", "https://auth.test/authorize"));
    assert_eq!(picker.view(&session).sign_in, SignInSnapshot::default());
}

#[test]
fn a_prepared_login_only_fills_a_screen_that_is_still_waiting_for_it() {
    let session = AuthRuntime::new();
    let mut picker = PickerRuntime::new();
    let prepared = PreparedLogin::for_tests(None);

    assert!(!picker.attach_prepared_sign_in(prepared.clone()));

    picker.open_sign_in_starting("Vercel", PickerParent::Elsewhere);
    assert!(picker.attach_prepared_sign_in(prepared.clone()));
    assert_eq!(
        picker.view(&session).sign_in.state(),
        crate::sign_in::SignInState::Polling
    );
    assert!(!picker.attach_prepared_sign_in(prepared));
}
