//! Unit tests for the `surface::provider_activation` module.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_auth::credentials::CredentialError;
use trogonai_harness_host::secrets::SecretError;
use trogonai_harness_types::provider::ProviderId;

use super::super::parse::RunDeps;
use super::*;
use std::sync::atomic::{AtomicU8, Ordering};
use trogonai_harness_auth::session::Session;
use trogonai_harness_auth::sign_in::Team;
use trogonai_harness_types::Credential;

struct UnreachableProcess;

#[async_trait]
impl trogonai_harness_host::ProcessSpawn for UnreachableProcess {
    async fn run(
        &self,
        _command: trogonai_harness_host::Command,
    ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        unreachable!("not exercised by this test")
    }
}

fn recording_deps() -> (RunDeps, Rc<RefCell<Vec<String>>>) {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let stdout_sink = Rc::clone(&sink);
    let stderr_sink = Rc::clone(&sink);
    let deps = RunDeps {
        process: Arc::new(UnreachableProcess),
        write_stdout: Rc::new(move |text| {
            stdout_sink.borrow_mut().push(text.to_owned());
            Ok(())
        }),
        write_stderr: Rc::new(move |text| {
            stderr_sink.borrow_mut().push(text.to_owned());
            Ok(())
        }),
        load_startup_state: Rc::new(|_, _| unreachable!("not exercised by this test")),
        load_catalog_startup_state: Rc::new(|_, _| unreachable!("not exercised by this test")),
        load_startup_state_without_credentials: Rc::new(|_, _| unreachable!("not exercised by this test")),
        load_startup_status: Rc::new(|_, _| unreachable!("not exercised by this test")),
        getenv: Rc::new(|_| unreachable!("not exercised by this test")),
        read_masked_key: Rc::new(|_| unreachable!("not exercised by this test")),
        setup_terminal_available: Rc::new(|| unreachable!("not exercised by this test")),
        run_login: Rc::new(|_provider| unreachable!("not exercised by this test")),
        run_logout: Rc::new(|_provider| unreachable!("not exercised by this test")),
        run_teams: Rc::new(|| unreachable!("not exercised by this test")),
        run_provider: Rc::new(|_provider, _model| unreachable!("not exercised by this test")),
        run_acp_server: Rc::new(|_, _| unreachable!("not exercised by this test")),
        execute_workspace_command: Rc::new(|_, _| unreachable!("not exercised by this test")),
        collect_doctor: Rc::new(|_, _, _| unreachable!("not exercised by this test")),
        lint_guidance: Rc::new(|_| unreachable!("not exercised by this test")),
        usage_host: Rc::new(|_| unreachable!("not exercised by this test")),
        set_user_preferences: Rc::new(|_| unreachable!("not exercised by this test")),
        run_upgrade: Rc::new(|_| unreachable!("not exercised by this test")),
        run_replay: Rc::new(|_| unreachable!("not exercised by this test")),
        realpath_cwd: Rc::new(|| unreachable!("not exercised by this test")),
        load_latest_session_summary: Rc::new(|_| unreachable!("not exercised by this test")),
        load_session_detail: Rc::new(|_, _| unreachable!("not exercised by this test")),
        recover_session: Rc::new(|_, _| unreachable!("not exercised by this test")),
        migrate_session: Rc::new(|_, _, _| unreachable!("not exercised by this test")),
        list_sessions_page: Rc::new(|_, _, _, _| unreachable!("not exercised by this test")),
        run_ask: Rc::new(|_, _, _, _| unreachable!("not exercised by this test")),
    };
    (deps, sink)
}

#[test]
fn provider_activation_error_uses_the_caller_prefix() {
    let (deps, stderr) = recording_deps();
    write_provider_activation_error(
        &deps,
        ProviderActivationCaller::ProviderCommand,
        "could not load settings",
    )
    .expect("write");
    assert_eq!(stderr.borrow()[0], "trogonai-agent provider: could not load settings\n");

    let (deps, stderr) = recording_deps();
    write_provider_activation_error(&deps, ProviderActivationCaller::ProviderLogin, "authorization denied")
        .expect("write");
    assert_eq!(stderr.borrow()[0], "trogonai-agent login: authorization denied\n");
}

#[test]
fn host_managed_auth_result_writes_the_message_and_a_newline() {
    let (deps, sink) = recording_deps();
    write_host_managed_auth_result(&deps).expect("write");
    assert_eq!(sink.borrow()[0], HOST_MANAGED_AUTH_MESSAGE);
    assert_eq!(sink.borrow()[1], "\n");
}

#[test]
fn preparation_failures_render_specific_notices() {
    assert_eq!(
        preparation_failure_text(ProviderId::Gateway, PreparationFailure::CredentialStorageUnavailable),
        "Vercel AI Gateway: Saved credential storage is unavailable. Check the saved credential, then retry."
    );
    assert_eq!(
        preparation_failure_text(ProviderId::Codex, PreparationFailure::CredentialAuthorityChanged),
        "Codex subscription: The credential account or team changed. Review authentication before retrying."
    );
}

#[test]
fn provider_login_failure_maps_storage_errors_to_preparation_text() {
    let (deps, stderr) = recording_deps();
    write_provider_login_failure(
        &deps,
        ProviderId::Gateway,
        ProviderActivationCaller::ProviderLogin,
        ProviderLoginFailure::Credential(CredentialError::Secrets(SecretError::Unreadable)),
    )
    .expect("write");
    assert_eq!(
        stderr.borrow()[0],
        "trogonai-agent login: Vercel AI Gateway: Saved credential storage is unavailable. Check the saved credential, then retry.\n"
    );
}

#[test]
fn validation_credential_for_team_builds_a_gateway_login_candidate() {
    let session = Session {
        issuer: "https://example.test".into(),
        client_id: "client".into(),
        access_token: Credential::new("access").expect("token"),
        refresh_token: Credential::new("refresh").expect("token"),
        expires_at: UnixMillis::new(1),
        scope: "scope".into(),
        token_type: "Bearer".into(),
        team_id: Some("rust-team-old".into()),
        team_slug: Some("old".into()),
    };
    let selection = TeamSelection::new(session, vec![Team::new("r-team", "slug-1", "Team One")]);
    let candidate = validation_credential_for_team(&selection, 0).expect("candidate");
    assert_eq!(candidate.source, CredentialSource::TrogonaiLogin);
    assert_eq!(candidate.gateway_team(), Some("r-team"));
}

#[test]
fn provider_login_failure_maps_oauth_denial_and_expiry() {
    let (deps, stderr) = recording_deps();
    write_provider_login_failure(
        &deps,
        ProviderId::Codex,
        ProviderActivationCaller::ProviderCommand,
        ProviderLoginFailure::AuthorizationDenied,
    )
    .expect("write");
    assert_eq!(stderr.borrow()[0], "trogonai-agent provider: authorization denied\n");

    let (deps, stderr) = recording_deps();
    write_provider_login_failure(
        &deps,
        ProviderId::Grok,
        ProviderActivationCaller::ProviderLogin,
        ProviderLoginFailure::AuthorizationExpired,
    )
    .expect("write");
    assert_eq!(
        stderr.borrow()[0],
        "trogonai-agent login: authorization expired; run trogonai-agent login again\n"
    );
}

#[test]
fn configured_provider_login_uses_environment_auth_rather_than_oauth() {
    let called = Rc::new(AtomicU8::new(0));
    let seen = Rc::clone(&called);
    let login: RunProviderLoginFn = Rc::new(move |_provider| {
        seen.fetch_add(1, Ordering::SeqCst);
        Err(ProviderLoginFailure::Failed)
    });
    let failure = run_provider_login(ProviderId::parse("custom").expect("a configured identity"), &login)
        .expect_err("configured routes do not start OAuth");
    assert!(matches!(
        failure,
        ProviderLoginFailure::ConfiguredProviderUsesEnvironmentAuth
    ));
    assert_eq!(called.load(Ordering::SeqCst), 0);

    let (deps, stderr) = recording_deps();
    write_provider_login_failure(
        &deps,
        ProviderId::parse("custom").expect("a configured identity"),
        ProviderActivationCaller::ProviderLogin,
        failure,
    )
    .expect("write");
    let line = stderr.borrow()[0].clone();
    assert!(
        line.contains("settings") && line.contains("trogonai-agent login"),
        "{line}"
    );
}
