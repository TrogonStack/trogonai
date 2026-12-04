//! Unit tests for the `surface::run::dialogue` module.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_auth::{
    BrowserRequest, ISSUER, Method, NoOAuthTransport, PollSeams, Request, Response, Session, TransportError,
};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Clock, MapEnvironment, NoSecretStore, NoUrlOpener, PrivateStore, Timer};
use trogonai_harness_types::{Credential, UnixMillis};

use super::*;

#[derive(Default)]
struct FakeDialogue {
    stdout: String,
    stderr: String,
    lines: VecDeque<String>,
}

impl FakeDialogue {
    fn answering(lines: &[&str]) -> Self {
        Self {
            lines: lines.iter().map(|line| (*line).to_owned()).collect(),
            ..Self::default()
        }
    }
}

impl DialogueSeam for FakeDialogue {
    fn write_stdout(&mut self, text: &str) -> io::Result<()> {
        self.stdout.push_str(text);
        Ok(())
    }

    fn write_stderr(&mut self, text: &str) -> io::Result<()> {
        self.stderr.push_str(text);
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(self.lines.pop_front())
    }
}

#[test]
fn an_oauth_denial_preparing_a_sign_in_is_told_as_authorization_denied() {
    assert_eq!(
        prepare_error_message(&PrepareError::OAuth(OAuthError::AccessDenied)),
        LOGIN_ACCESS_DENIED
    );
}

#[test]
fn a_device_code_running_out_mid_poll_is_told_as_expired_rather_than_failed() {
    assert_eq!(
        sign_in_failure_message(&SignInError::Poll(PollError::TimedOut)),
        LOGIN_EXPIRED
    );
}

#[test]
fn an_unnamed_sign_in_failure_uses_the_fallback_message() {
    assert_eq!(
        sign_in_failure_message(&SignInError::Grant(GrantError::NoRefreshToken)),
        LOGIN_FAILED
    );
    assert_eq!(sign_in_failure_message(&SignInError::Cancelled), LOGIN_FAILED);
}

#[test]
fn a_teams_request_refused_outright_is_told_as_failing_to_list_teams() {
    assert_eq!(teams_error_message(&TeamsError::Refused), TEAMS_REQUEST_FAILED);
}

#[test]
fn no_session_asking_for_teams_is_told_to_log_in_first() {
    assert_eq!(teams_error_message(&TeamsError::NoSession), TEAMS_NO_SESSION);
}

#[test]
fn a_denied_refresh_while_switching_teams_is_told_as_authorization_denied() {
    assert_eq!(
        teams_error_message(&TeamsError::Renewal(CredentialError::OAuth(OAuthError::AccessDenied))),
        TEAMS_ACCESS_DENIED
    );
}

#[test]
fn a_session_that_changed_underneath_a_team_change_is_told_to_try_again() {
    assert_eq!(
        team_change_error_message(&TeamChangeError::SessionChanged),
        TEAMS_SESSION_CHANGED
    );
}

#[test]
fn running_out_of_input_at_the_team_prompt_is_told_as_no_team_selected() {
    assert_eq!(
        team_change_error_message(&TeamChangeError::InvalidSelection),
        TEAMS_NO_TEAM_SELECTED
    );
}

fn teams() -> Vec<Team> {
    vec![
        Team::new("team_a", "acme", "Acme"),
        Team::new("team_b", "globex", "Globex"),
    ]
}

#[test]
fn pressing_enter_at_the_team_prompt_takes_the_offered_default() {
    let mut dialogue = FakeDialogue::answering(&[""]);

    let index = ask_team_index(&mut dialogue, &teams(), 0).expect("the default row");

    assert_eq!(index, 0);
    assert!(dialogue.stdout.contains("Select a Vercel team for AI Gateway"));
    assert!(dialogue.stdout.contains("1. Acme (acme) (default)"));
    assert!(dialogue.stdout.contains("2. Globex (globex)"));
    assert!(dialogue.stdout.contains("Team [1]: "));
}

#[test]
fn a_number_off_the_list_is_asked_again_until_a_real_one_comes() {
    let mut dialogue = FakeDialogue::answering(&["nine", "9", "2"]);

    let index = ask_team_index(&mut dialogue, &teams(), 0).expect("the second row");

    assert_eq!(index, 1);
    assert_eq!(dialogue.stdout.matches(TEAM_ANSWER_RETRY).count(), 2);
}

#[test]
fn formatted_login_output_preserves_the_bounded_output_limit() {
    let mut dialogue = FakeDialogue::default();
    let oversized = "x".repeat(513);

    let error = write_stdout_fmt(&mut dialogue, format_args!("{oversized}"))
        .expect_err("the fixed-size buffer cannot hold this line");

    assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    assert!(dialogue.stdout.is_empty());
}

#[test]
fn input_ending_before_an_answer_is_told_as_no_team_selected_rather_than_hanging() {
    let mut dialogue = FakeDialogue::answering(&[]);

    let error = ask_team_index(&mut dialogue, &teams(), 0).unwrap_err();

    assert!(matches!(error, TeamRowError::InvalidSelection));
}

#[test]
fn an_interactive_team_picker_moves_redraws_and_takes_the_highlighted_team() {
    let mut dialogue = FakeDialogue::default();
    let input = trogonai_harness_host::terminal_input::ScriptedTerminalInput::new(b"\x1b[B\r");

    let index = select_team_interactive(
        &mut dialogue,
        &trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode,
        &input,
        &teams(),
        0,
    )
    .expect("the highlighted row");

    assert_eq!(index, 1);
    assert!(dialogue.stdout.contains("\x1b[2K  › 1. Acme (acme) (current)\n"));
    assert!(dialogue.stdout.contains("\x1b[2A\r"));
    assert!(dialogue.stdout.contains("\x1b[2K  › 2. Globex (globex)\n"));
    assert_eq!(
        input.polled_timeouts(),
        vec![
            PollTimeout::Until(Duration::from_millis(25)),
            PollTimeout::Until(Duration::from_millis(25)),
        ]
    );
}

#[test]
fn cancelling_an_interactive_team_picker_selects_no_team() {
    let mut dialogue = FakeDialogue::default();
    let input = trogonai_harness_host::terminal_input::ScriptedTerminalInput::new(&[3]);

    let error = select_team_interactive(
        &mut dialogue,
        &trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode,
        &input,
        &teams(),
        0,
    )
    .unwrap_err();

    assert!(matches!(error, TeamRowError::InvalidSelection));
}

#[test]
fn logging_out_of_a_machine_that_was_never_signed_in_says_so_and_succeeds() {
    assert_eq!(
        report_and_capture(trogonai_harness_auth::LogoutResult::default()),
        (
            ArmOutcome::HandledSuccess,
            "No trogonai-agent login session found.\n".to_owned(),
            String::new(),
        )
    );
}

#[test]
fn a_clean_sign_out_says_signed_out_and_succeeds() {
    let result = trogonai_harness_auth::LogoutResult {
        session_deleted: true,
        ..trogonai_harness_auth::LogoutResult::default()
    };
    assert_eq!(
        report_and_capture(result),
        (
            ArmOutcome::HandledSuccess,
            "Signed out of trogonai.\n".to_owned(),
            String::new(),
        )
    );
}

#[test]
fn a_removal_that_is_not_yet_durable_fails_and_says_so_instead_of_signed_out() {
    let result = trogonai_harness_auth::LogoutResult {
        session_deleted: true,
        local_durability_failed: true,
        ..trogonai_harness_auth::LogoutResult::default()
    };
    assert_eq!(
        report_and_capture(result),
        (
            ArmOutcome::HandledFailure,
            String::new(),
            "trogonai-agent logout: failed to durably remove saved Trogonai login\n".to_owned(),
        )
    );
}

#[test]
fn a_token_still_live_at_the_issuer_is_a_warning_rather_than_a_failed_sign_out() {
    let result = trogonai_harness_auth::LogoutResult {
        session_deleted: true,
        remote_revocation_failed: true,
        ..trogonai_harness_auth::LogoutResult::default()
    };
    assert_eq!(
        report_and_capture(result),
        (
            ArmOutcome::HandledSuccess,
            "Signed out of trogonai.\n".to_owned(),
            format!("{REMOTE_REVOCATION_WARNING}\n"),
        )
    );
}

fn report_and_capture(result: trogonai_harness_auth::LogoutResult) -> (ArmOutcome, String, String) {
    let mut dialogue = FakeDialogue::default();
    let outcome = report_logout(&mut dialogue, result).expect("capturing output succeeds");
    (outcome, dialogue.stdout, dialogue.stderr)
}

struct StoppedTime;

impl Clock for StoppedTime {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000)
    }

    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
}

#[async_trait]
impl Timer for StoppedTime {
    async fn sleep(&self, _duration: Duration) {}
}

fn session_store(home: &Arc<MemoryPrivateDir>, time: &Arc<StoppedTime>) -> SessionStore {
    SessionStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::clone(time) as Arc<dyn Clock>,
        Arc::clone(time) as Arc<dyn Timer>,
    )
}

#[test]
fn logging_out_end_to_end_against_an_empty_store_reports_nothing_to_sign_out_of() {
    let home = MemoryPrivateDir::new();
    let time = Arc::new(StoppedTime);
    let store = session_store(&home, &time);
    let mut dialogue = FakeDialogue::default();

    let outcome = block_on(run_logout(
        &mut dialogue,
        &store,
        &NoOAuthTransport,
        &CancelToken::new(),
    ))
    .expect("capturing output succeeds");

    assert_eq!(outcome, ArmOutcome::HandledSuccess);
    assert_eq!(dialogue.stdout, "No trogonai-agent login session found.\n");
    assert!(dialogue.stderr.is_empty());
}

fn credential(value: &str) -> Credential {
    Credential::new(value).expect("a non-empty token")
}

fn signed_in_session() -> Session {
    Session {
        issuer: ISSUER.to_owned(),
        client_id: "client".to_owned(),
        access_token: credential("access"),
        refresh_token: credential("refresh"),
        expires_at: UnixMillis::new(i64::MAX),
        scope: "openid offline_access".to_owned(),
        token_type: "Bearer".to_owned(),
        team_slug: None,
        team_id: None,
    }
}

/// A transport that answers only the Vercel teams endpoint.
struct TeamsTransport {
    body: &'static str,
}

#[async_trait]
impl OAuthTransport for TeamsTransport {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        assert_eq!(request.method, Method::Get);
        assert!(request.url.contains("vercel.com/v2/teams"));
        Ok(Response::accepted(trogonai_harness_auth::SecretBytes::from_text(
            self.body,
        )))
    }
}

#[test]
fn switching_teams_end_to_end_asks_by_number_and_writes_the_chosen_team_down() {
    let home = MemoryPrivateDir::new();
    let time = Arc::new(StoppedTime);
    let store = session_store(&home, &time);
    block_on(store.save_new(&signed_in_session(), &CancelToken::new())).expect("a writable home");

    let transport = TeamsTransport {
        body: r#"{"teams":[{"id":"team_a","slug":"acme","name":"Acme"},{"id":"team_b","slug":"globex","name":"Globex"}]}"#,
    };
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&store, &secrets, &transport, &env, time.as_ref());
    let mut dialogue = FakeDialogue::answering(&["2"]);

    let outcome = block_on(run_teams(
        &mut dialogue,
        &resolver,
        &store,
        &CancelToken::new(),
        &trogonai_harness_host::terminal_mode::NoTerminalMode,
        &trogonai_harness_host::terminal_input::NoTerminalInput,
    ))
    .expect("capturing output succeeds");

    assert_eq!(outcome, ArmOutcome::HandledSuccess);
    assert!(dialogue.stdout.contains("Team [1]: "));
    assert!(dialogue.stdout.ends_with("Selected Vercel team: Globex (globex).\n"));
    let saved = block_on(store.read()).expect("a session is still there");
    assert_eq!(saved.team_id.as_deref(), Some("team_b"));
    assert_eq!(saved.team_slug.as_deref(), Some("globex"));
}

#[test]
fn switching_teams_with_no_session_is_told_to_log_in_first() {
    let home = MemoryPrivateDir::new();
    let time = Arc::new(StoppedTime);
    let store = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&store, &secrets, &NoOAuthTransport, &env, time.as_ref());
    let mut dialogue = FakeDialogue::default();

    let outcome = block_on(run_teams(
        &mut dialogue,
        &resolver,
        &store,
        &CancelToken::new(),
        &trogonai_harness_host::terminal_mode::NoTerminalMode,
        &trogonai_harness_host::terminal_input::NoTerminalInput,
    ))
    .expect("capturing output succeeds");

    assert_eq!(outcome, ArmOutcome::HandledFailure);
    assert_eq!(dialogue.stderr, TEAMS_NO_SESSION);
}

struct NobodyAsks;

#[async_trait]
impl BrowserRequest for NobodyAsks {
    async fn asked_within(&self, _slice: Duration) -> bool {
        false
    }
}

fn aborted_sign_in_setup() -> (
    SessionStore,
    MapEnvironment,
    Arc<StoppedTime>,
    CancelToken,
    NobodyAsks,
    NoUrlOpener,
    NoOAuthTransport,
) {
    let home = MemoryPrivateDir::new();
    let time = Arc::new(StoppedTime);
    let store = session_store(&home, &time);
    (
        store,
        MapEnvironment::new(),
        time,
        CancelToken::new(),
        NobodyAsks,
        NoUrlOpener,
        NoOAuthTransport,
    )
}

#[test]
fn a_prepare_failure_is_returned_without_printing() {
    let (store, env, time, cancel, browser, opener, transport) = aborted_sign_in_setup();
    let sign_in = SignIn::new(&store, &transport, &env, time.as_ref());
    let seams = PollSeams {
        clock: time.as_ref(),
        timer: time.as_ref(),
        cancel: &cancel,
        browser: &browser,
        opener: &opener,
    };
    let mut dialogue = FakeDialogue::default();

    let finish = block_on(run_sign_in(
        &mut dialogue,
        &sign_in,
        &cancel,
        false,
        &seams,
        &trogonai_harness_host::terminal_mode::NoTerminalMode,
        &trogonai_harness_host::terminal_input::NoTerminalInput,
    ))
    .expect("capturing output succeeds");

    assert!(matches!(finish, SignInFinish::Aborted(SignInAbort::Prepare(_))));
    assert!(
        dialogue.stderr.is_empty(),
        "login returns the error so the caller prints it once"
    );
    assert!(dialogue.stdout.is_empty());
}

#[test]
fn run_login_prints_a_prepare_failure_once() {
    let (store, env, time, cancel, browser, opener, transport) = aborted_sign_in_setup();
    let sign_in = SignIn::new(&store, &transport, &env, time.as_ref());
    let seams = PollSeams {
        clock: time.as_ref(),
        timer: time.as_ref(),
        cancel: &cancel,
        browser: &browser,
        opener: &opener,
    };
    let mut dialogue = FakeDialogue::default();

    let outcome = block_on(run_login(
        &mut dialogue,
        &sign_in,
        &cancel,
        false,
        &seams,
        &trogonai_harness_host::terminal_mode::NoTerminalMode,
        &trogonai_harness_host::terminal_input::NoTerminalInput,
    ))
    .expect("capturing output succeeds");

    assert_eq!(outcome, ArmOutcome::HandledFailure);
    assert_eq!(dialogue.stderr, LOGIN_FAILED);
    assert_eq!(dialogue.stderr.matches("failed to sign in").count(), 1);
}
