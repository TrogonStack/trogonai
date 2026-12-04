use std::future::Future;
use std::sync::Mutex;

use trogonai_harness_host::SecretError;

use crate::credentials::{CatalogPublicOnly, MISSING_CREDENTIAL_MESSAGE};
use crate::oauth::OAuthError;
use crate::status::MissingHelpSurface;
use crate::{RecordCredentialFailureOptions, classify_credential_failure};

use super::*;

const NOW: UnixMillis = UnixMillis::new(1_700_000_000_000);

fn token(raw: &str) -> Credential {
    Credential::new(raw).expect("a non-empty credential")
}

fn signed_in() -> SelectedCredential {
    SelectedCredential {
        token: token("trogonai-login-token"),
        source: CredentialSource::TrogonaiLogin,
        account_id: None,
        team_id: Some("r-team".to_owned()),
        team_slug: Some("acme".to_owned()),
        refresh_after: Some(UnixMillis::new(NOW.as_millis() + 60_000)),
    }
}

fn saved_key() -> SelectedCredential {
    SelectedCredential::new(token("sk-saved"), CredentialSource::StoredKey)
}

/// A machine holding whichever credentials a test says it holds.
#[derive(Debug)]
struct Machine {
    holds: Vec<CredentialSource>,
    empty_on_load: Vec<CredentialSource>,
    unreadable: Vec<CredentialSource>,
    answers_with: Option<CredentialSource>,
    loaded: Mutex<Vec<CredentialSource>>,
}

impl Machine {
    fn holding(sources: &[CredentialSource]) -> Self {
        Self {
            holds: sources.to_vec(),
            empty_on_load: Vec::new(),
            unreadable: Vec::new(),
            answers_with: None,
            loaded: Mutex::new(Vec::new()),
        }
    }

    fn but_empty_on_load(mut self, source: CredentialSource) -> Self {
        self.empty_on_load.push(source);
        self
    }

    fn but_unreadable(mut self, source: CredentialSource) -> Self {
        self.unreadable.push(source);
        self
    }

    fn answering_for(mut self, source: CredentialSource) -> Self {
        self.answers_with = Some(source);
        self
    }

    fn loads(&self) -> Vec<CredentialSource> {
        self.loaded.lock().expect("a lock nobody poisoned").clone()
    }
}

#[async_trait]
impl CredentialDirectory for Machine {
    async fn source_exists(&self, source: CredentialSource) -> bool {
        self.holds.contains(&source)
    }

    async fn load_source(
        &self,
        source: CredentialSource,
        _cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        self.loaded.lock().expect("a lock nobody poisoned").push(source);
        if self.unreadable.contains(&source) {
            return Err(CredentialError::Secrets(SecretError::Unreadable));
        }
        if !self.holds.contains(&source) || self.empty_on_load.contains(&source) {
            return Ok(None);
        }
        Ok(Some(SelectedCredential::new(
            token(&format!("token-{}", source.label())),
            self.answers_with.unwrap_or(source),
        )))
    }
}

fn cancel() -> CancelToken {
    CancelToken::new()
}

fn run<F: Future>(future: F) -> F::Output {
    futures_executor::block_on(future)
}

#[test]
fn a_session_with_nothing_signed_in_answers_nothing() {
    let runtime = AuthRuntime::new();

    assert!(runtime.gateway_credential(NOW).is_none());
    assert!(runtime.api_key(NOW).is_none());
    assert!(runtime.gateway_team(NOW).is_none());
    assert_eq!(runtime.credential_source(), None);
    assert!(!runtime.credential_needs_refresh(NOW));
    assert_eq!(
        runtime.catalog_access(NOW),
        CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential)
    );
    assert_eq!(
        runtime.status(NOW).missing_help(MissingHelpSurface::Cli),
        Some(MISSING_CREDENTIAL_MESSAGE)
    );
}

#[test]
fn a_request_is_addressed_by_the_name_a_rename_cannot_take_away() {
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());

    assert_eq!(runtime.gateway_team(NOW), Some("r-team"));
    assert_eq!(runtime.status(NOW).team(), Some("acme"));
}

#[test]
fn a_credential_past_its_deadline_is_not_sent_but_still_says_who_can_renew_it() {
    let mut runtime = AuthRuntime::new();
    let past = UnixMillis::new(NOW.as_millis() - 1);
    runtime.adopt(SelectedCredential {
        refresh_after: Some(past),
        ..signed_in()
    });

    assert!(runtime.gateway_credential(NOW).is_none());
    assert!(runtime.credential_needs_refresh(NOW));
    assert_eq!(
        runtime.credential_source(),
        Some(CredentialSource::TrogonaiLogin),
        "an expired session is not the same as no session"
    );
    assert!(runtime.status(NOW).is_expired());
}

#[test]
fn a_renewal_that_failed_outranks_the_credential_it_left_behind() {
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());
    runtime.record_refresh_failure();

    assert_eq!(
        runtime.catalog_access(NOW),
        CatalogAccess::PublicOnly(CatalogPublicOnly::CredentialRefreshFailed(
            CredentialSource::TrogonaiLogin
        ))
    );
}

#[test]
fn a_session_with_nothing_signed_in_has_no_renewal_to_have_failed() {
    let mut runtime = AuthRuntime::new();
    runtime.record_refresh_failure();

    assert_eq!(
        runtime.catalog_access(NOW),
        CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential)
    );
}

#[test]
fn adopting_a_credential_clears_the_renewal_that_failed_before_it() {
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());
    runtime.record_refresh_failure();
    runtime.adopt(signed_in());

    assert!(matches!(
        runtime.catalog_access(NOW),
        CatalogAccess::Authenticated { .. }
    ));
}

#[test]
fn the_same_credential_arriving_again_is_not_a_change() {
    let mut runtime = AuthRuntime::new();

    assert!(runtime.adopt(signed_in()), "the first one is always a change");
    assert!(!runtime.adopt(signed_in()));
}

#[test]
fn a_team_named_only_by_the_name_nothing_reads_is_not_a_change() {
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());

    let renamed = SelectedCredential {
        team_slug: Some("acme-rockets".to_owned()),
        ..signed_in()
    };

    assert!(
        !runtime.adopt(renamed),
        "the team a request is addressed to did not move"
    );
}

#[test]
fn a_new_deadline_is_a_change_even_when_the_token_is_the_same() {
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());

    let renewed = SelectedCredential {
        refresh_after: Some(UnixMillis::new(NOW.as_millis() + 3_600_000)),
        ..signed_in()
    };

    assert!(runtime.adopt(renewed));
}

#[test]
fn adopting_a_saved_key_makes_reading_the_store_worth_reporting_again() {
    let mut runtime = AuthRuntime::new();
    runtime.record_startup_status(StoredKeyReadStatus::Unavailable, false);
    runtime.adopt(saved_key());

    assert_eq!(runtime.view().stored_key_status, StoredKeyReadStatus::NotAttempted);
}

#[test]
fn the_screen_offers_the_credentials_that_are_not_the_one_answering() {
    let mut runtime = AuthRuntime::new();
    runtime.adopt(saved_key());
    runtime.adopt(signed_in());

    let view = runtime.view();

    assert_eq!(view.active_source, Some(CredentialSource::TrogonaiLogin));
    assert!(view.available_inactive_sources.contains(CredentialSource::StoredKey));
    assert!(
        !view
            .available_inactive_sources
            .contains(CredentialSource::TrogonaiLogin)
    );
    assert!(view.refreshable);
    assert_eq!(view.selected_team, Some("r-team".to_owned()));
    assert!(runtime.source_inventory().contains(CredentialSource::TrogonaiLogin));
}

#[test]
fn passing_on_the_first_run_picker_is_remembered() {
    let mut runtime = AuthRuntime::new();
    assert!(!runtime.view().onboarding_skipped);

    runtime.skip_onboarding();

    assert!(runtime.view().onboarding_skipped);
}

#[test]
fn only_a_signed_in_session_has_a_team_to_choose() {
    let mut runtime = AuthRuntime::new();
    let team = SelectedTeam::new("s-team", "globex");
    assert!(!runtime.adopt_team(&team), "nothing is signed in");

    runtime.adopt(saved_key());
    assert!(!runtime.adopt_team(&team), "a saved key has no team");

    runtime.adopt(signed_in());
    assert!(runtime.adopt_team(&team));
    assert_eq!(runtime.gateway_team(NOW), Some("s-team"));
    assert!(!runtime.adopt_team(&team), "it is already that team");
}

#[test]
fn a_look_at_the_machine_names_what_it_holds() {
    let machine = Machine::holding(&[CredentialSource::VercelOidcToken, CredentialSource::StoredKey]);
    let mut runtime = AuthRuntime::new();

    run(runtime.refresh_source_inventory(&machine));

    let inventory = runtime.source_inventory();
    assert!(inventory.contains(CredentialSource::VercelOidcToken));
    assert!(inventory.contains(CredentialSource::StoredKey));
    assert!(!inventory.contains(CredentialSource::TrogonaiLogin));
    assert!(!runtime.trogonai_login_session_available());
}

#[test]
fn a_source_that_has_gone_quiet_still_holds_the_credential_in_use() {
    let machine = Machine::holding(&[]);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(saved_key());

    run(runtime.refresh_source_inventory(&machine));

    assert!(runtime.source_inventory().contains(CredentialSource::StoredKey));
}

#[test]
fn a_session_named_only_because_it_is_in_use_is_not_one_to_change_team_on() {
    let machine = Machine::holding(&[]);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());

    run(runtime.refresh_source_inventory(&machine));

    assert!(runtime.source_inventory().contains(CredentialSource::TrogonaiLogin));
    assert!(!runtime.trogonai_login_session_available());

    run(runtime.refresh_source_inventory(&Machine::holding(&[CredentialSource::TrogonaiLogin])));

    assert!(runtime.trogonai_login_session_available());
}

#[test]
fn signing_in_with_a_named_source_takes_what_it_holds() {
    let machine = Machine::holding(&[CredentialSource::AiGatewayApiKey]);
    let mut runtime = AuthRuntime::new();

    let changed = run(runtime.select_source(CredentialSource::AiGatewayApiKey, &machine, &cancel()))
        .expect("a source that reads");

    assert_eq!(changed, Some(true));
    assert_eq!(runtime.credential_source(), Some(CredentialSource::AiGatewayApiKey));
}

#[test]
fn a_source_with_nothing_to_offer_is_not_signed_in_with() {
    let machine = Machine::holding(&[]);
    let mut runtime = AuthRuntime::new();

    let changed =
        run(runtime.select_source(CredentialSource::StoredKey, &machine, &cancel())).expect("a source that reads");

    assert_eq!(changed, None);
    assert_eq!(runtime.credential_source(), None);
}

#[test]
fn a_source_that_answers_for_somewhere_else_is_refused() {
    let machine = Machine::holding(&[CredentialSource::StoredKey]).answering_for(CredentialSource::TrogonaiLogin);
    let mut runtime = AuthRuntime::new();

    let refusal = run(runtime.select_source(CredentialSource::StoredKey, &machine, &cancel()))
        .expect_err("a credential from somewhere else");

    assert!(matches!(
        refusal,
        SelectionError::SourceMismatch {
            asked: CredentialSource::StoredKey,
            answered: CredentialSource::TrogonaiLogin,
        }
    ));
    assert_eq!(runtime.credential_source(), None);
}

#[test]
fn renewing_is_only_asked_of_the_session_that_is_signed_in() {
    let machine = Machine::holding(&[CredentialSource::TrogonaiLogin]);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(saved_key());

    let changed = run(runtime.refresh_trogonai_login_if_needed(&machine, &cancel(), NOW)).expect("nothing to renew");

    assert!(!changed);
    assert!(machine.loads().is_empty());
}

#[test]
fn a_session_past_its_deadline_with_nothing_left_to_renew_from_says_so() {
    let machine = Machine::holding(&[]);
    let mut runtime = AuthRuntime::new();
    let mut expired = signed_in();
    expired.refresh_after = Some(UnixMillis::new(NOW.as_millis() - 1));
    runtime.adopt(expired);

    let refusal =
        run(runtime.refresh_trogonai_login_if_needed(&machine, &cancel(), NOW)).expect_err("a session that is gone");

    assert!(matches!(refusal, SelectionError::SessionGone));
}

#[test]
fn a_session_still_good_that_cannot_be_read_back_is_left_alone() {
    let machine = Machine::holding(&[]);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());

    let changed =
        run(runtime.refresh_trogonai_login_if_needed(&machine, &cancel(), NOW)).expect("a session that is still good");

    assert!(!changed);
    assert_eq!(runtime.credential_source(), Some(CredentialSource::TrogonaiLogin));
}

#[test]
fn a_source_that_answers_nothing_when_read_is_dropped_from_the_inventory() {
    let machine = Machine::holding(&[CredentialSource::VercelOidcToken, CredentialSource::StoredKey])
        .but_empty_on_load(CredentialSource::VercelOidcToken);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());

    run(runtime.reconcile_after_trogonai_login_logout(&machine, &cancel())).expect("sources that read");

    assert_eq!(runtime.credential_source(), Some(CredentialSource::StoredKey));
    assert!(!runtime.source_inventory().contains(CredentialSource::VercelOidcToken));
}

#[test]
fn a_source_that_cannot_be_read_stops_the_walk() {
    let machine = Machine::holding(&[CredentialSource::VercelOidcToken, CredentialSource::StoredKey])
        .but_unreadable(CredentialSource::VercelOidcToken);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());

    let refusal = run(runtime.reconcile_after_trogonai_login_logout(&machine, &cancel()))
        .expect_err("a source that will not read");

    assert!(matches!(refusal, SelectionError::Credential(_)));
    assert_eq!(machine.loads(), vec![CredentialSource::VercelOidcToken]);
}

#[test]
fn a_session_that_ends_up_with_nothing_asks_to_be_set_up_again() {
    let machine = Machine::holding(&[]);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());
    runtime.skip_onboarding();

    let moved = run(runtime.reconcile_after_trogonai_login_logout(&machine, &cancel())).expect("sources that read");

    assert!(moved);
    assert_eq!(runtime.credential_source(), None);
    assert!(!runtime.view().onboarding_skipped);
}

#[test]
fn signing_out_of_a_session_that_was_not_in_use_only_looks_again() {
    let machine = Machine::holding(&[CredentialSource::StoredKey]);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(saved_key());

    let reconciled =
        run(runtime.reconcile_after_trogonai_login_logout(&machine, &cancel())).expect("sources that read");

    assert!(!reconciled);
    assert_eq!(runtime.credential_source(), Some(CredentialSource::StoredKey));
    assert!(machine.loads().is_empty());
}

#[test]
fn signing_out_of_the_session_in_use_moves_to_what_is_left() {
    let machine = Machine::holding(&[CredentialSource::StoredKey]);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());

    let reconciled =
        run(runtime.reconcile_after_trogonai_login_logout(&machine, &cancel())).expect("sources that read");

    assert!(reconciled);
    assert_eq!(runtime.credential_source(), Some(CredentialSource::StoredKey));
}

#[test]
fn signing_out_of_the_only_source_leaves_nothing_signed_in() {
    let machine = Machine::holding(&[]);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());
    runtime.record_refresh_failure();

    let reconciled =
        run(runtime.reconcile_after_trogonai_login_logout(&machine, &cancel())).expect("sources that read");

    assert!(reconciled);
    assert_eq!(runtime.credential_source(), None);
    assert_eq!(
        runtime.catalog_access(NOW),
        CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential)
    );
}

#[test]
fn a_classified_failure_outranks_the_credential_it_left_behind_for_catalog_access() {
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());
    let failure = classify_credential_failure(
        CredentialSource::TrogonaiLogin,
        &CredentialError::OAuth(OAuthError::RequestFailed),
    );
    runtime.record_credential_failure(failure, RecordCredentialFailureOptions { notify: true });

    assert_eq!(
        runtime.catalog_access(NOW),
        CatalogAccess::PublicOnly(CatalogPublicOnly::CredentialRefreshFailed(
            CredentialSource::TrogonaiLogin
        ))
    );
}

#[test]
fn a_failure_episode_deduplicates_and_clears_on_adoption() {
    let mut runtime = AuthRuntime::new();
    runtime.adopt(signed_in());
    let failure = classify_credential_failure(
        CredentialSource::TrogonaiLogin,
        &CredentialError::OAuth(OAuthError::InvalidGrant),
    );

    assert!(!runtime.record_credential_failure(failure, RecordCredentialFailureOptions { notify: false }));
    assert_eq!(runtime.credential_failure(), Some(failure));
    assert!(runtime.record_credential_failure(failure, RecordCredentialFailureOptions { notify: true }));
    assert!(!runtime.record_credential_failure(failure, RecordCredentialFailureOptions { notify: false }));
    assert!(!runtime.record_credential_failure(failure, RecordCredentialFailureOptions { notify: true }));

    runtime.adopt(saved_key());
    assert_eq!(runtime.credential_failure(), None);
}

#[test]
fn signing_out_of_a_subscription_in_use_clears_it_and_looks_again() {
    let machine = Machine::holding(&[CredentialSource::StoredKey]);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(SelectedCredential::new(
        token("codex-token"),
        CredentialSource::ChatgptSubscription,
    ));

    let reconciled = run(runtime.reconcile_after_chatgpt_logout(&machine));

    assert!(reconciled);
    assert_eq!(runtime.credential_source(), None);
    assert!(
        !runtime
            .source_inventory()
            .contains(CredentialSource::ChatgptSubscription)
    );
}

#[test]
fn signing_out_of_a_subscription_that_was_not_in_use_only_looks_again() {
    let machine = Machine::holding(&[CredentialSource::GrokSubscription, CredentialSource::StoredKey]);
    let mut runtime = AuthRuntime::new();
    runtime.adopt(saved_key());
    run(runtime.refresh_source_inventory(&machine));

    let reconciled = run(runtime.reconcile_after_grok_logout(&machine));

    assert!(reconciled);
    assert_eq!(runtime.credential_source(), Some(CredentialSource::StoredKey));
}
