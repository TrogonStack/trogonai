use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{MapEnvironment, NoSecretStore, PrivateStore, Timer};

use super::*;
use crate::secret::SecretBytes;
use crate::session::ISSUER;
use crate::status::MissingHelpSurface;
use crate::subscription_session::SubscriptionSession;
use crate::transport::{Authorization, NoOAuthTransport, Request, Response, TransportError};

/// A clock stopped at one moment, which only moves when something waits.
struct FakeTime {
    elapsed: Mutex<Duration>,
}

impl FakeTime {
    fn at(millis: u64) -> Arc<Self> {
        Arc::new(Self {
            elapsed: Mutex::new(Duration::from_millis(millis)),
        })
    }
}

impl Clock for FakeTime {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + self.elapsed()
    }

    fn elapsed(&self) -> Duration {
        *self.elapsed.lock().expect("no test panics holding this")
    }
}

#[async_trait]
impl Timer for FakeTime {
    async fn sleep(&self, duration: Duration) {
        *self.elapsed.lock().expect("no test panics holding this") += duration;
    }
}

/// A store that holds one value under one name, and remembers what it was
/// asked for.
#[derive(Default)]
struct FakeSecretStore {
    /// The name the value is stored under: the gateway key's, unless a
    /// test says otherwise.
    key: Option<String>,
    value: Option<String>,
    disabled: bool,
    unreadable: bool,
    asked: Mutex<Vec<String>>,
}

impl FakeSecretStore {
    fn holding(value: &str) -> Self {
        Self::holding_under(Profile::API_KEY_FILE, value)
    }

    fn holding_under(key: &str, value: &str) -> Self {
        Self {
            key: Some(key.to_owned()),
            value: Some(value.to_owned()),
            ..Self::default()
        }
    }

    fn holds(&self, key: &str) -> bool {
        self.value.is_some() && self.key.as_deref() == Some(key)
    }

    fn disabled() -> Self {
        Self {
            disabled: true,
            ..Self::default()
        }
    }

    fn unreadable() -> Self {
        Self {
            unreadable: true,
            ..Self::default()
        }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("no test panics holding this").clone()
    }
}

#[async_trait]
impl SecretStore for FakeSecretStore {
    fn backend_label(&self) -> &str {
        "test credential store"
    }

    fn is_disabled(&self) -> bool {
        self.disabled
    }

    async fn load(&self, key: &str) -> Result<Option<String>, SecretError> {
        self.asked
            .lock()
            .expect("no test panics holding this")
            .push(key.to_owned());
        if self.unreadable {
            return Err(SecretError::Unreadable);
        }
        Ok(self.holds(key).then(|| self.value.clone()).flatten())
    }

    async fn presence(&self, key: &str) -> SecretStorePresence {
        self.asked
            .lock()
            .expect("no test panics holding this")
            .push(format!("presence:{key}"));
        if self.unreadable {
            return SecretStorePresence::Unavailable;
        }
        if self.holds(key) {
            SecretStorePresence::Present
        } else {
            SecretStorePresence::Missing
        }
    }

    async fn store(&self, _key: &str, _value: &str) -> Result<(), SecretError> {
        Err(SecretError::WriteFailed("a test store writes nothing".into()))
    }

    async fn delete(&self, _key: &str) -> Result<(), SecretError> {
        Ok(())
    }
}

/// An issuer that answers discovery and hands back a fresh grant.
struct RefreshingIssuer {
    requests: Mutex<Vec<String>>,
}

impl RefreshingIssuer {
    fn new() -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("no test panics holding this").clone()
    }
}

#[async_trait]
impl OAuthTransport for RefreshingIssuer {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        self.requests
            .lock()
            .expect("no test panics holding this")
            .push(request.url.to_owned());
        if request.url.ends_with("/.well-known/openid-configuration") {
            return Ok(Response::accepted(SecretBytes::from_text(&format!(
                "{{\"issuer\":\"{ISSUER}\",\
                 \"device_authorization_endpoint\":\"{ISSUER}/device\",\
                 \"token_endpoint\":\"{ISSUER}/token\"}}"
            ))));
        }
        Ok(Response::accepted(SecretBytes::from_text(
            "{\"access_token\":\"fresh-access\",\
             \"refresh_token\":\"fresh-refresh\",\
             \"expires_in\":3600,\
             \"scope\":\"openid offline_access\",\
             \"token_type\":\"Bearer\"}",
        )))
    }
}

/// A configured-provider registry that answers for the labels it was handed
/// and remembers which label resolution asked about.
struct FakeConfiguredProviders {
    slots: Vec<(&'static str, ConfiguredCredentialSlot)>,
    asked: Mutex<Vec<String>>,
}

impl FakeConfiguredProviders {
    fn declaring(slots: Vec<(&'static str, ConfiguredCredentialSlot)>) -> Self {
        Self {
            slots,
            asked: Mutex::new(Vec::new()),
        }
    }

    fn empty() -> Self {
        Self::declaring(Vec::new())
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("no test panics holding this").clone()
    }
}

impl ConfiguredProviderCredentials for FakeConfiguredProviders {
    fn credential_slot(&self, label: &str) -> Option<ConfiguredCredentialSlot> {
        self.asked
            .lock()
            .expect("no test panics holding this")
            .push(label.to_owned());
        self.slots
            .iter()
            .find(|(name, _)| *name == label)
            .map(|(_, slot)| slot.clone())
    }
}

fn configured(label: &str) -> ProviderId {
    ProviderId::parse(label).expect("a configured identity")
}

fn session_store(home: &Arc<MemoryPrivateDir>, time: &Arc<FakeTime>) -> SessionStore {
    SessionStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::clone(time) as Arc<dyn Clock>,
        Arc::clone(time) as Arc<dyn Timer>,
    )
}

fn token(value: &str) -> Credential {
    Credential::new(value).expect("a non-empty token")
}

fn signed_in_session(expires_at: i64) -> Session {
    Session {
        issuer: ISSUER.to_owned(),
        client_id: "client".to_owned(),
        access_token: token("stale-access"),
        refresh_token: token("stale-refresh"),
        expires_at: UnixMillis::new(expires_at),
        scope: "openid offline_access".to_owned(),
        token_type: "Bearer".to_owned(),
        team_slug: Some("vercel-labs".to_owned()),
        team_id: Some("rust-fixture-team".to_owned()),
    }
}

fn login_credential(refresh_after: Option<i64>) -> SelectedCredential {
    SelectedCredential {
        token: token("login-token"),
        source: CredentialSource::TrogonaiLogin,
        account_id: None,
        team_id: Some("rust-fixture-team".to_owned()),
        team_slug: None,
        refresh_after: refresh_after.map(UnixMillis::new),
    }
}

#[test]
fn the_stored_key_label_says_which_backend_answered() {
    assert!(source_label(CredentialSource::StoredKey).contains(STORED_KEY_BACKEND_LABEL));
    assert!(
        UNREADABLE_STORE_MESSAGE.contains(STORED_KEY_BACKEND_LABEL),
        "a person told their key is unreadable has to be told where it is"
    );
    for source in [
        CredentialSource::VercelOidcToken,
        CredentialSource::AiGatewayApiKey,
        CredentialSource::TrogonaiLogin,
    ] {
        assert_ne!(source_label(source), source_label(CredentialSource::StoredKey));
    }
}

#[test]
fn only_a_session_credential_can_be_renewed_without_asking_again() {
    assert!(source_refreshable(CredentialSource::TrogonaiLogin));
    assert!(source_refreshable(CredentialSource::ChatgptSubscription));
    assert!(source_refreshable(CredentialSource::GrokSubscription));
    for source in [
        CredentialSource::VercelOidcToken,
        CredentialSource::AiGatewayApiKey,
        CredentialSource::StoredKey,
        CredentialSource::HostManaged,
    ] {
        assert!(!source_refreshable(source));
    }
}

#[test]
fn auth_mode_accepts_only_local_and_host_managed_process_values() {
    assert_eq!(AuthMode::parse(None).unwrap(), AuthMode::Local);
    assert_eq!(AuthMode::parse(Some("local")).unwrap(), AuthMode::Local);
    assert_eq!(AuthMode::parse(Some("host-managed")).unwrap(), AuthMode::HostManaged);
    assert!(AuthMode::parse(Some("host_managed")).is_err());
    assert!(AuthMode::parse(Some("")).is_err());
}

#[test]
fn host_managed_catalog_access_is_authenticated_without_local_headers() {
    let access = CatalogAccess::HostManaged;
    assert_eq!(access.authorization_credential(), None);
    assert_eq!(access.account_id(), None);
    assert_eq!(access.team_context(), None);
    assert_eq!(access.credential_source(), Some(CredentialSource::HostManaged));
    assert_eq!(access.public_only_reason(), None);
    assert_eq!(access.public_fallback_after_rejection(), None);
}

#[test]
fn public_credential_guidance_spells_trogonai_lowercase() {
    assert!(MISSING_CREDENTIAL_MESSAGE.starts_with("trogonai-agent needs"));
    assert!(MISSING_INTERACTIVE_CREDENTIAL_MESSAGE.starts_with("trogonai-agent needs"));
    assert!(UNREADABLE_STORE_MESSAGE.starts_with("trogonai-agent could"));
}

#[test]
fn each_surface_is_told_to_run_its_own_commands_in_one_order() {
    let command_line = [
        MISSING_CREDENTIAL_MESSAGE.find("trogonai-agent login"),
        MISSING_CREDENTIAL_MESSAGE.find("trogonai-agent setup"),
        MISSING_CREDENTIAL_MESSAGE.find(API_KEY_VARIABLE),
    ];
    let interactive = [
        MISSING_INTERACTIVE_CREDENTIAL_MESSAGE.find("/login"),
        MISSING_INTERACTIVE_CREDENTIAL_MESSAGE.find("/provider"),
        MISSING_INTERACTIVE_CREDENTIAL_MESSAGE.find(API_KEY_VARIABLE),
    ];

    for offsets in [command_line, interactive] {
        let found: Vec<usize> = offsets.iter().map(|at| at.expect("named")).collect();
        assert!(
            found[0] < found[1] && found[1] < found[2],
            "signing in comes before a key, and a key before a variable"
        );
    }
}

#[test]
fn a_gateway_request_names_a_team_by_id_before_its_slug() {
    let credential = SelectedCredential {
        token: token("token"),
        source: CredentialSource::TrogonaiLogin,
        account_id: None,
        team_id: Some("rust-fixture-team".to_owned()),
        team_slug: Some("vercel-labs".to_owned()),
        refresh_after: None,
    };

    assert_eq!(credential.gateway_team(), Some("rust-fixture-team"));
}

#[test]
fn a_public_only_decision_can_carry_neither_a_credential_nor_a_team() {
    let missing = catalog_access_at(None, UnixMillis::new(0));
    assert_eq!(
        missing.public_only_reason(),
        Some(CatalogPublicOnlyReason::NoCredential)
    );
    assert_eq!(missing.credential_source(), None);
    assert_eq!(missing.authorization_credential(), None);
    assert_eq!(missing.team_context(), None);

    let refresh_failed = catalog_access_after_refresh_failure(CredentialSource::TrogonaiLogin);
    assert_eq!(
        refresh_failed.public_only_reason(),
        Some(CatalogPublicOnlyReason::CredentialRefreshFailed)
    );
    assert_eq!(
        refresh_failed.credential_source(),
        Some(CredentialSource::TrogonaiLogin)
    );

    let rejected = CatalogAccess::PublicOnly(CatalogPublicOnly::AuthenticatedCredentialRejected(
        CredentialSource::StoredKey,
    ));
    assert_eq!(
        rejected.public_only_reason(),
        Some(CatalogPublicOnlyReason::AuthenticatedCredentialRejected)
    );
    assert_eq!(rejected.credential_source(), Some(CredentialSource::StoredKey));
    assert_eq!(rejected.authorization_credential(), None);
    assert_eq!(rejected.team_context(), None);
}

#[test]
fn a_signed_in_session_authorizes_its_own_teams_catalog() {
    let login = login_credential(None);

    let access = catalog_access_at(Some(&login), UnixMillis::new(0));

    assert_eq!(access.credential_source(), Some(CredentialSource::TrogonaiLogin));
    assert_eq!(
        access.authorization_credential().map(Credential::expose),
        Some("login-token")
    );
    assert_eq!(access.team_context(), Some("rust-fixture-team"));
}

#[test]
fn a_signed_in_session_needs_a_fresh_token_and_a_named_team() {
    let mut login = login_credential(Some(10));

    let expired = catalog_access_at(Some(&login), UnixMillis::new(10));
    assert_eq!(
        expired.public_only_reason(),
        Some(CatalogPublicOnlyReason::TrogonaiLoginRefreshRequired)
    );
    assert_eq!(expired.authorization_credential(), None);
    assert_eq!(expired.team_context(), None);

    login.refresh_after = None;
    login.team_id = None;
    let missing_team = catalog_access_at(Some(&login), UnixMillis::new(10));
    assert_eq!(
        missing_team.public_only_reason(),
        Some(CatalogPublicOnlyReason::TrogonaiLoginTeamRequired)
    );
    assert_eq!(missing_team.authorization_credential(), None);
    assert_eq!(missing_team.team_context(), None);
}

#[test]
fn a_team_the_gateway_would_refuse_is_not_a_named_team() {
    let credential = token("login-token");

    let access = catalog_access_for_credential(
        Some(CredentialSource::TrogonaiLogin),
        &credential,
        Some("a team with spaces"),
    );

    assert_eq!(
        access.public_only_reason(),
        Some(CatalogPublicOnlyReason::TrogonaiLoginTeamRequired),
        "a team that would need percent-encoding names no team the gateway has"
    );
}

#[test]
fn an_authenticated_decision_falls_back_to_public_exactly_once() {
    for source in [
        CredentialSource::VercelOidcToken,
        CredentialSource::AiGatewayApiKey,
        CredentialSource::StoredKey,
    ] {
        let credential = SelectedCredential {
            token: token("token"),
            source,
            account_id: None,
            team_id: None,
            team_slug: Some("vercel-labs".to_owned()),
            refresh_after: None,
        };

        let authenticated = catalog_access_at(Some(&credential), UnixMillis::new(0));
        assert_eq!(authenticated.public_only_reason(), None);
        assert_eq!(authenticated.credential_source(), Some(source));
        assert_eq!(
            authenticated.authorization_credential().map(Credential::expose),
            Some("token")
        );
        assert_eq!(authenticated.team_context(), Some("vercel-labs"));

        let fallback = authenticated
            .public_fallback_after_rejection()
            .expect("an authenticated decision has a public fallback");
        assert_eq!(
            fallback.public_only_reason(),
            Some(CatalogPublicOnlyReason::AuthenticatedCredentialRejected)
        );
        assert_eq!(fallback.credential_source(), Some(source));
        assert_eq!(fallback.authorization_credential(), None);
        assert_eq!(fallback.team_context(), None);
        assert_eq!(
            fallback.public_fallback_after_rejection(),
            None,
            "falling back twice is a retry loop"
        );

        assert_eq!(
            authenticated
                .with_explicit_authority()
                .public_fallback_after_rejection(),
            None,
            "an explicit choice does not cross billing boundaries after rejection"
        );
    }
}

#[test]
fn subscription_catalog_access_never_sends_refresh_due_credentials() {
    for source in [
        CredentialSource::ChatgptSubscription,
        CredentialSource::GrokSubscription,
    ] {
        let credential = SelectedCredential {
            token: token("expired-subscription-token"),
            source,
            account_id: Some("rust-acct-123".to_owned()),
            team_id: None,
            team_slug: None,
            refresh_after: Some(UnixMillis::new(10)),
        };

        let access = catalog_access_at(Some(&credential), UnixMillis::new(10));
        assert_eq!(
            access.public_only_reason(),
            Some(CatalogPublicOnlyReason::CredentialRefreshRequired)
        );
        assert_eq!(access.credential_source(), Some(source));
        assert_eq!(access.authorization_credential(), None);
        assert_eq!(access.account_id(), None);
    }
}

#[test]
fn catalog_access_isolates_provider_subscription_credentials() {
    let chatgpt_token = token("chatgpt-secret");
    let chatgpt = catalog_access_for_credential(
        Some(CredentialSource::ChatgptSubscription),
        &chatgpt_token,
        Some("chatgpt-account"),
    );
    assert_eq!(chatgpt.credential_source(), Some(CredentialSource::ChatgptSubscription));
    assert_eq!(
        chatgpt.authorization_credential().map(Credential::expose),
        Some("chatgpt-secret")
    );
    assert_eq!(chatgpt.team_context(), None);
    assert_eq!(chatgpt.public_fallback_after_rejection(), None);

    let grok = SelectedCredential {
        token: token("grok-secret"),
        source: CredentialSource::GrokSubscription,
        account_id: Some("acct_grok".to_owned()),
        team_id: None,
        team_slug: None,
        refresh_after: None,
    };
    let access = catalog_access_at(Some(&grok), UnixMillis::new(0));
    assert_eq!(access.account_id(), Some("acct_grok"));
    assert_eq!(access.team_context(), None);
}

#[test]
fn an_empty_team_is_no_team_rather_than_an_empty_query_value() {
    let credential = token("token");

    let access = catalog_access_for_credential(Some(CredentialSource::StoredKey), &credential, Some(""));

    assert_eq!(access.team_context(), None);
}

#[test]
fn a_credential_refreshed_inside_its_own_skew_lasts_until_it_expires() {
    assert_eq!(
        credential_refresh_after(UnixMillis::new(130_000), None),
        UnixMillis::new(70_000)
    );
    assert_eq!(
        credential_refresh_after(UnixMillis::new(130_000), Some(UnixMillis::new(100_000))),
        UnixMillis::new(130_000),
        "a grant shorter than the skew would otherwise be due the moment it arrived"
    );
    assert_eq!(
        credential_refresh_after(UnixMillis::new(200_000), Some(UnixMillis::new(100_000))),
        UnixMillis::new(140_000)
    );
}

#[test]
fn each_source_can_be_loaded_without_walking_precedence() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new()
        .with(OIDC_TOKEN_VARIABLE, "oidc-token")
        .with(API_KEY_VARIABLE, "api-key");
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());
    let cancel = CancelToken::new();

    let resolution = block_on(resolver.resolve(LoadMode::RefreshIfNeeded, &cancel));
    let first = resolution.credential.expect("the environment answered");
    assert_eq!(first.source, CredentialSource::VercelOidcToken);
    assert_eq!(first.token.expose(), "oidc-token");

    let api_key = block_on(resolver.load_source(CredentialSource::AiGatewayApiKey, &cancel))
        .expect("an environment read cannot fail")
        .expect("the variable is set");
    assert_eq!(api_key.source, CredentialSource::AiGatewayApiKey);
    assert_eq!(api_key.token.expose(), "api-key");

    assert!(block_on(resolver.source_exists(CredentialSource::AiGatewayApiKey)).unwrap());
    assert!(block_on(resolver.source_exists(CredentialSource::VercelOidcToken)).unwrap());
    assert!(!block_on(resolver.source_exists(CredentialSource::StoredKey)).unwrap());
    assert!(!block_on(resolver.source_exists(CredentialSource::TrogonaiLogin)).unwrap());
}

#[test]
fn a_remembered_choice_outranks_the_environment() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new()
        .with(OIDC_TOKEN_VARIABLE, "oidc-token")
        .with(API_KEY_VARIABLE, "api-key");
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());

    let resolution = block_on(resolver.resolve_preferring(
        LoadMode::RefreshIfNeeded,
        Some(CredentialSource::AiGatewayApiKey),
        &CancelToken::new(),
    ));

    let credential = resolution.credential.expect("the chosen source answered");
    assert_eq!(credential.source, CredentialSource::AiGatewayApiKey);
    assert_eq!(credential.token.expose(), "api-key");
}

#[test]
fn a_remembered_choice_that_no_longer_resolves_never_crosses_to_precedence() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new().with(API_KEY_VARIABLE, "api-key");
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());

    let resolution = block_on(resolver.resolve_preferring(
        LoadMode::RefreshIfNeeded,
        Some(CredentialSource::TrogonaiLogin),
        &CancelToken::new(),
    ));

    assert!(
        resolution.credential.is_none(),
        "an explicit trogonai-agent login must not authorize an environment key from another billing boundary"
    );
    assert_eq!(resolution.trogonai_login_status, TrogonaiLoginReadStatus::Absent);
}

#[test]
fn no_remembered_choice_resolves_exactly_as_precedence_does() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new()
        .with(OIDC_TOKEN_VARIABLE, "oidc-token")
        .with(API_KEY_VARIABLE, "api-key");
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());
    let cancel = CancelToken::new();

    let preferred = block_on(resolver.resolve_preferring(LoadMode::RefreshIfNeeded, None, &cancel));
    let plain = block_on(resolver.resolve(LoadMode::RefreshIfNeeded, &cancel));

    assert_eq!(preferred, plain);
}

#[test]
fn a_session_is_never_refreshed_while_it_is_only_being_reported_on() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000_000);
    let sessions = session_store(&home, &time);
    block_on(sessions.save_new(&signed_in_session(1_000), &CancelToken::new())).expect("save a signed-in session");
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());
    let cancel = CancelToken::new();

    let reported = block_on(resolver.resolve(LoadMode::Stored, &cancel));
    let credential = reported.credential.expect("the session is there");
    assert_eq!(credential.source, CredentialSource::TrogonaiLogin);
    assert_eq!(credential.token.expose(), "stale-access");

    let refreshing = block_on(resolver.resolve(LoadMode::RefreshIfNeeded, &cancel));
    assert!(
        refreshing.credential.is_none(),
        "the other mode does reach for the transport, which is what stored mode avoids"
    );
    assert_eq!(refreshing.trogonai_login_status, TrogonaiLoginReadStatus::Unavailable);

    let preferred =
        block_on(resolver.resolve_preferring(LoadMode::Stored, Some(CredentialSource::TrogonaiLogin), &cancel));
    assert_eq!(
        preferred.credential.expect("the session is there").token.expose(),
        "stale-access"
    );
}

#[test]
fn an_expired_session_is_refreshed_and_the_new_grant_is_stored() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000_000);
    let sessions = session_store(&home, &time);
    block_on(sessions.save_new(&signed_in_session(1_000), &CancelToken::new())).expect("a writable home");
    let issuer = RefreshingIssuer::new();
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &issuer, &env, time.as_ref());

    let resolution = block_on(resolver.resolve(LoadMode::RefreshIfNeeded, &CancelToken::new()));

    let credential = resolution.credential.expect("a refreshed credential");
    assert_eq!(credential.token.expose(), "fresh-access");
    assert_eq!(credential.source, CredentialSource::TrogonaiLogin);
    assert_eq!(credential.gateway_team(), Some("rust-fixture-team"));
    assert_eq!(
        credential.refresh_after,
        Some(UnixMillis::new(1_000_000 + 3_600_000 - 60_000))
    );

    let stored = block_on(sessions.read()).expect("the session was replaced, not dropped");
    assert_eq!(stored.access_token.expose(), "fresh-access");
    assert_eq!(
        stored.refresh_token.expose(),
        "fresh-refresh",
        "a rotated refresh token has to be the one that is kept"
    );
    assert_eq!(stored.expires_at, UnixMillis::new(1_000_000 + 3_600_000));
    assert_eq!(
        issuer.requests(),
        vec![
            format!("{ISSUER}/.well-known/openid-configuration"),
            format!("{ISSUER}/token"),
        ]
    );
}

#[test]
fn only_a_signed_in_session_has_a_token_that_renewing_could_change() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new().with(API_KEY_VARIABLE, "api-key");
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());

    let token = block_on(resolver.refresh_trogonai_login_token(
        CredentialSource::AiGatewayApiKey,
        CredentialRefreshMode::IfNeeded,
        &CancelToken::new(),
    ))
    .expect("a source that renews nothing cannot fail");

    assert_eq!(
        token, None,
        "an environment variable is not renewed, so it is not handed back as if it had been"
    );
}

#[test]
fn the_complete_credential_refresher_ignores_non_refreshable_sources() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new().with(API_KEY_VARIABLE, "api-key");
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());
    let cancel = CancelToken::new();

    for source in [
        CredentialSource::VercelOidcToken,
        CredentialSource::AiGatewayApiKey,
        CredentialSource::StoredKey,
    ] {
        let credential =
            block_on(resolver.refresh_credential_for_account(source, CredentialRefreshMode::Force, None, &cancel))
                .expect("a source that renews nothing cannot fail");
        assert_eq!(credential, None, "{source:?} should not refresh");
    }
}

#[test]
fn a_session_nothing_signed_into_has_no_token_to_hand_back() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());

    let token = block_on(resolver.refresh_trogonai_login_token(
        CredentialSource::TrogonaiLogin,
        CredentialRefreshMode::IfNeeded,
        &CancelToken::new(),
    ))
    .expect("an absent session is not a failure");

    assert_eq!(token, None);
}

#[test]
fn a_live_session_hands_back_its_token_without_spending_the_refresh() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    block_on(sessions.save_new(&signed_in_session(1_000_000), &CancelToken::new())).expect("a writable home");
    let issuer = RefreshingIssuer::new();
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &issuer, &env, time.as_ref());

    let token = block_on(resolver.refresh_trogonai_login_token(
        CredentialSource::TrogonaiLogin,
        CredentialRefreshMode::IfNeeded,
        &CancelToken::new(),
    ))
    .expect("nothing had to be renewed");

    assert_eq!(token.expect("the session answered").expose(), "stale-access");
    assert!(
        issuer.requests().is_empty(),
        "a token that is still good is not traded in for another one"
    );
}

#[test]
fn asking_for_a_renewal_gets_one_whether_or_not_it_was_due() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    block_on(sessions.save_new(&signed_in_session(1_000_000), &CancelToken::new())).expect("a writable home");
    let issuer = RefreshingIssuer::new();
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &issuer, &env, time.as_ref());

    let token = block_on(resolver.refresh_trogonai_login_token(
        CredentialSource::TrogonaiLogin,
        CredentialRefreshMode::Force,
        &CancelToken::new(),
    ))
    .expect("the issuer answered");

    assert_eq!(token.expect("a fresh grant").expose(), "fresh-access");
    assert_eq!(
        block_on(sessions.read())
            .expect("the session is still there")
            .access_token
            .expose(),
        "fresh-access"
    );
}

#[test]
fn a_stored_key_goes_in_under_the_name_the_read_looks_for() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());

    let refused = block_on(resolver.store_api_key(&token("sk-typed")));

    assert!(
        matches!(refused, Err(SecretError::WriteFailed(_))),
        "a host with no store says so rather than pretending the key is saved"
    );
}

#[test]
fn a_disabled_store_is_never_asked_and_is_not_reported_as_empty() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = FakeSecretStore::disabled();
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());
    let cancel = CancelToken::new();

    for mode in [LoadMode::Stored, LoadMode::RefreshIfNeeded] {
        let resolution = block_on(resolver.resolve(mode, &cancel));
        assert_eq!(resolution.credential, None);
        assert_eq!(
            resolution.stored_key_status,
            StoredKeyReadStatus::NotAttempted,
            "a store nobody asked has not been found to be empty"
        );
    }
    assert!(
        block_on(resolver.resolve_preferring(LoadMode::Stored, Some(CredentialSource::StoredKey), &cancel))
            .credential
            .is_none()
    );
    assert!(
        secrets.asked().is_empty(),
        "a disabled store is not read, chosen or not"
    );
}

#[test]
fn a_stored_key_is_read_only_through_the_injected_store() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = FakeSecretStore::holding("injected-test-value");
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());

    let resolution = block_on(resolver.resolve(LoadMode::Stored, &CancelToken::new()));

    assert_eq!(secrets.asked(), vec![Profile::API_KEY_FILE.to_owned()]);
    assert_eq!(
        resolution.stored_key_status,
        StoredKeyReadStatus::NotAttempted,
        "the status says why the store was silent, and it was not"
    );
    let credential = resolution.credential.expect("the store answered");
    assert_eq!(credential.source, CredentialSource::StoredKey);
    assert_eq!(credential.token.expose(), "injected-test-value");
}

#[test]
fn a_store_that_cannot_be_read_is_not_the_same_as_an_empty_one() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let unreadable = FakeSecretStore::unreadable();
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &unreadable, &NoOAuthTransport, &env, time.as_ref());

    let resolution = block_on(resolver.resolve(LoadMode::Stored, &CancelToken::new()));

    assert_eq!(unreadable.asked().len(), 1);
    assert_eq!(resolution.credential, None);
    assert_eq!(resolution.stored_key_status, StoredKeyReadStatus::Unavailable);

    let empty = FakeSecretStore::default();
    let resolver = CredentialResolver::new(&sessions, &empty, &NoOAuthTransport, &env, time.as_ref());
    let resolution = block_on(resolver.resolve(LoadMode::Stored, &CancelToken::new()));
    assert_eq!(
        resolution.stored_key_status,
        StoredKeyReadStatus::NotFound,
        "a person with no key needs different advice from one with a key nobody can read"
    );
}

#[test]
fn a_credential_from_the_environment_arrives_without_the_whitespace_around_it() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new()
        .with(API_KEY_VARIABLE, "  api-key\n")
        .with(OIDC_TOKEN_VARIABLE, " \t\r\n");
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());

    let resolution = block_on(resolver.resolve(LoadMode::Stored, &CancelToken::new()));

    let credential = resolution.credential.expect("the api key answered");
    assert_eq!(
        credential.source,
        CredentialSource::AiGatewayApiKey,
        "a variable holding only whitespace holds nothing"
    );
    assert_eq!(
        credential.token.expose(),
        "api-key",
        "a file-backed key must not send its trailing newline to the gateway"
    );
    assert!(!block_on(resolver.source_exists(CredentialSource::VercelOidcToken)).unwrap());
}

#[test]
fn a_status_report_names_the_session_without_renewing_it() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000_000);
    let sessions = session_store(&home, &time);
    block_on(sessions.save_new(&signed_in_session(1_000), &CancelToken::new())).expect("a writable home");
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());

    let status = block_on(resolver.status_snapshot_for_provider(None, None, &CancelToken::new()));

    assert_eq!(status.active_source(), Some(CredentialSource::TrogonaiLogin));
    assert_eq!(
        status.team(),
        Some("vercel-labs"),
        "a person is shown the name they chose"
    );
    assert!(
        status.is_expired(),
        "a report says the session is past its deadline instead of quietly renewing it"
    );
    assert!(status.refreshable());
}

#[test]
fn a_store_that_cannot_be_asked_leaves_the_status_saying_so() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = FakeSecretStore::unreadable();
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());

    let status = block_on(resolver.status_snapshot_for_provider(None, None, &CancelToken::new()));

    assert_eq!(status.active_source(), None);
    assert_eq!(status.stored_key_status(), StoredKeyReadStatus::Unavailable);
    assert_eq!(
        status.missing_help(MissingHelpSurface::Cli),
        Some(UNREADABLE_STORE_MESSAGE),
        "somebody whose store cannot be read is not told to sign in"
    );
}

#[test]
fn a_provider_status_names_the_route_and_which_families_are_present() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new().with(API_KEY_VARIABLE, "api-key");
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());
    let cancel = CancelToken::new();

    let codex = block_on(resolver.status_snapshot_for_provider(Some(ProviderId::Codex), None, &cancel));
    assert_eq!(codex.active_source(), None);
    assert_eq!(codex.required_source(), Some(CredentialSource::ChatgptSubscription));
    assert!(codex.gateway_connected());
    assert!(!codex.chatgpt_connected());
    assert!(!codex.grok_connected());
    assert_eq!(
        codex.missing_help(MissingHelpSurface::Cli),
        Some(MISSING_CHATGPT_CREDENTIAL_MESSAGE)
    );

    let gateway = block_on(resolver.status_snapshot_for_provider(
        Some(ProviderId::Gateway),
        Some(CredentialSource::AiGatewayApiKey),
        &cancel,
    ));
    assert_eq!(gateway.active_source(), Some(CredentialSource::AiGatewayApiKey));
    assert!(gateway.gateway_connected());
}

/// A status asked about a route reports that route's credential, not
/// whichever one ranks highest.
///
/// The case that matters is a machine holding both: a gateway key outranks
/// a subscription in the provider-blind walk, so a report that does not
/// name the route says `AI_GATEWAY_API_KEY` while a Grok turn is served by
/// the subscription. `trogonai-agent doctor` said exactly that, which is the one
/// question `doctor` exists to answer.
#[test]
fn a_status_for_a_route_names_that_route_and_not_the_highest_ranked_key() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new().with(API_KEY_VARIABLE, "api-key");
    let grok_store = sessions.subscription_store(Profile::GROK_AUTH_FILE, "grok-auth.lock", "Grok");
    let mutation = block_on(grok_store.begin(&CancelToken::new())).expect("a writable home");
    block_on(mutation.save(&SubscriptionSession {
        access_token: token("grok-access"),
        refresh_token: token("grok-refresh"),
        expires_at: UnixMillis::new(9_000_000),
        account_id: "r-acct".to_owned(),
    }))
    .expect("a writable home");
    drop(mutation);
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());
    let cancel = CancelToken::new();

    let grok = block_on(resolver.status_snapshot_for_provider(Some(ProviderId::Grok), None, &cancel));
    assert_eq!(
        grok.active_source(),
        Some(CredentialSource::GrokSubscription),
        "the Grok route is served by the subscription, so that is what it is signed in with"
    );
    assert!(
        grok.gateway_connected(),
        "the gateway key is still there, and saying so is not the same as claiming it serves this route"
    );
    assert!(grok.grok_connected());

    // False-pass guard: without the route the answer really is different,
    // so the assertion above is about the argument and not about the
    // fixture happening to hold only one credential.
    let blind = block_on(resolver.status_snapshot_for_provider(None, None, &cancel));
    assert_eq!(blind.active_source(), Some(CredentialSource::AiGatewayApiKey));
}

/// An issuer that answers discovery, a refresh, and the list of teams.
struct TeamsIssuer {
    teams: &'static str,
    seen: Mutex<Vec<(String, Option<String>)>>,
}

impl TeamsIssuer {
    fn listing(teams: &'static str) -> Self {
        Self {
            teams,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn seen(&self) -> Vec<(String, Option<String>)> {
        self.seen.lock().expect("no test panics holding this").clone()
    }
}

#[async_trait]
impl OAuthTransport for TeamsIssuer {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        self.seen.lock().expect("no test panics holding this").push((
            request.url.to_owned(),
            request.authorization.map(|authorization| match authorization {
                Authorization::Bearer(token) => token.expose().to_owned(),
                Authorization::Preformatted(value) => value.to_owned(),
            }),
        ));
        if request.url.ends_with("/.well-known/openid-configuration") {
            return Ok(Response::accepted(SecretBytes::from_text(&format!(
                "{{\"issuer\":\"{ISSUER}\",\
                 \"device_authorization_endpoint\":\"{ISSUER}/device\",\
                 \"token_endpoint\":\"{ISSUER}/token\"}}"
            ))));
        }
        if request.url.ends_with("/token") {
            return Ok(Response::accepted(SecretBytes::from_text(
                "{\"access_token\":\"fresh-access\",\
                 \"refresh_token\":\"fresh-refresh\",\
                 \"expires_in\":3600,\
                 \"scope\":\"openid offline_access\",\
                 \"token_type\":\"Bearer\"}",
            )));
        }
        Ok(Response::accepted(SecretBytes::from_text(self.teams)))
    }
}

const TEAM_LIST: &str = r#"{"teams":[{"id":"rust-fixture-team","slug":"vercel-labs","name":"Vercel Labs"}]}"#;

#[test]
fn a_machine_nobody_is_signed_in_on_has_no_teams_to_offer() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let issuer = TeamsIssuer::listing(TEAM_LIST);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &issuer, &env, time.as_ref());

    let refusal = block_on(resolver.team_selection(&CancelToken::new())).expect_err("nobody is signed in");

    assert!(matches!(refusal, TeamsError::NoSession));
    assert!(
        issuer.seen().is_empty(),
        "there is no token to ask with, so nothing is asked"
    );
}

#[test]
fn the_teams_of_a_signed_in_account_are_read_with_its_own_token() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    block_on(sessions.save_new(&signed_in_session(9_000_000), &CancelToken::new())).expect("a writable home");
    let issuer = TeamsIssuer::listing(TEAM_LIST);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &issuer, &env, time.as_ref());

    let selection = block_on(resolver.team_selection(&CancelToken::new())).expect("the issuer answered");

    assert_eq!(selection.teams().len(), 1);
    assert_eq!(selection.current_team(), Some("rust-fixture-team"));
    assert_eq!(
        issuer.seen(),
        vec![(crate::teams::TEAMS_ENDPOINT.to_owned(), Some("stale-access".to_owned()))],
        "a session that is still good is not renewed first"
    );
}

#[test]
fn an_expired_session_is_renewed_before_its_teams_are_asked_for() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000_000);
    let sessions = session_store(&home, &time);
    block_on(sessions.save_new(&signed_in_session(1_000), &CancelToken::new())).expect("a writable home");
    let issuer = TeamsIssuer::listing(TEAM_LIST);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &secrets, &issuer, &env, time.as_ref());

    block_on(resolver.team_selection(&CancelToken::new())).expect("the issuer answered");

    let asked = issuer.seen();
    assert_eq!(
        asked.last().expect("the teams were asked for"),
        &(crate::teams::TEAMS_ENDPOINT.to_owned(), Some("fresh-access".to_owned())),
        "the renewed token is the one the list is asked for with"
    );
}
#[test]
fn a_configured_bearer_slot_resolves_the_variable_it_names() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new().with("CUSTOM_PROVIDER_KEY", "configured-token");
    let registry = FakeConfiguredProviders::declaring(vec![(
        "custom",
        ConfiguredCredentialSlot::Bearer {
            env_var: "CUSTOM_PROVIDER_KEY".to_owned(),
        },
    )]);
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref())
        .with_configured_providers(&registry);

    let resolution = block_on(resolver.resolve_for_provider(
        LoadMode::RefreshIfNeeded,
        configured("custom"),
        None,
        &CancelToken::new(),
    ));

    let credential = resolution.credential.expect("the configured slot answered");
    assert_eq!(credential.source, CredentialSource::Configured);
    assert_eq!(credential.token.expose(), "configured-token");
    assert_eq!(credential.account_id, None);
    assert_eq!(credential.gateway_team(), None);
    assert_eq!(registry.asked(), vec!["custom".to_owned()]);
}

#[test]
fn a_configured_bearer_variable_that_is_unset_answers_nothing_rather_than_the_gateway() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = FakeSecretStore::holding("stored-key");
    let env = MapEnvironment::new()
        .with(OIDC_TOKEN_VARIABLE, "oidc-token")
        .with(API_KEY_VARIABLE, "api-key");
    let registry = FakeConfiguredProviders::declaring(vec![(
        "custom",
        ConfiguredCredentialSlot::Bearer {
            env_var: "CUSTOM_PROVIDER_KEY".to_owned(),
        },
    )]);
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref())
        .with_configured_providers(&registry);

    let resolution = block_on(resolver.resolve_for_provider(
        LoadMode::RefreshIfNeeded,
        configured("custom"),
        None,
        &CancelToken::new(),
    ));

    assert_eq!(
        resolution,
        Resolution::default(),
        "a configured route with an empty slot must not borrow a gateway credential"
    );
    assert!(
        !secrets
            .asked()
            .iter()
            .any(|asked| asked.ends_with(Profile::API_KEY_FILE)),
        "the stored key belongs to another billing boundary and is never read for this route"
    );
}

#[test]
fn a_configured_provider_with_no_variable_set_uses_the_key_saved_for_it() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = FakeSecretStore::holding_under("api-key-custom", "saved-token");
    let env = MapEnvironment::new();
    let registry = FakeConfiguredProviders::declaring(vec![(
        "custom",
        ConfiguredCredentialSlot::ApiKeyHeader {
            env_var: "CUSTOM_PROVIDER_KEY".to_owned(),
        },
    )]);
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref())
        .with_configured_providers(&registry);

    let resolution = block_on(resolver.resolve_for_provider(
        LoadMode::RefreshIfNeeded,
        configured("custom"),
        None,
        &CancelToken::new(),
    ));

    let credential = resolution.credential.expect("the saved key answered");
    assert_eq!(credential.source, CredentialSource::Configured);
    assert_eq!(credential.token.expose(), "saved-token");
    assert_eq!(secrets.asked(), vec!["api-key-custom".to_owned()]);
}

#[test]
fn a_configured_providers_variable_wins_over_the_key_saved_for_it() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = FakeSecretStore::holding_under("api-key-custom", "saved-token");
    let env = MapEnvironment::new().with("CUSTOM_PROVIDER_KEY", "shell-token");
    let registry = FakeConfiguredProviders::declaring(vec![(
        "custom",
        ConfiguredCredentialSlot::Bearer {
            env_var: "CUSTOM_PROVIDER_KEY".to_owned(),
        },
    )]);
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref())
        .with_configured_providers(&registry);

    let resolution = block_on(resolver.resolve_for_provider(
        LoadMode::RefreshIfNeeded,
        configured("custom"),
        None,
        &CancelToken::new(),
    ));

    assert_eq!(
        resolution.credential.expect("the variable answered").token.expose(),
        "shell-token"
    );
    assert!(
        secrets.asked().is_empty(),
        "the store is not read when the shell answers"
    );
}

#[test]
fn a_key_saved_for_one_provider_is_never_used_for_another() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = FakeSecretStore::holding_under("api-key-other", "other-token");
    let env = MapEnvironment::new();
    let registry = FakeConfiguredProviders::declaring(vec![(
        "custom",
        ConfiguredCredentialSlot::Bearer {
            env_var: "CUSTOM_PROVIDER_KEY".to_owned(),
        },
    )]);
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref())
        .with_configured_providers(&registry);

    let resolution = block_on(resolver.resolve_for_provider(
        LoadMode::RefreshIfNeeded,
        configured("custom"),
        None,
        &CancelToken::new(),
    ));

    assert_eq!(resolution, Resolution::default());
}

#[test]
fn a_configured_provider_with_no_credential_slot_sends_an_empty_token() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let registry = FakeConfiguredProviders::declaring(vec![("local", ConfiguredCredentialSlot::None)]);
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref())
        .with_configured_providers(&registry);

    let resolution = block_on(resolver.resolve_for_provider(
        LoadMode::RefreshIfNeeded,
        configured("local"),
        None,
        &CancelToken::new(),
    ));

    let credential = resolution
        .credential
        .expect("a slot that sends no header still resolves a route");
    assert_eq!(credential.source, CredentialSource::Configured);
    assert_eq!(credential.token.expose(), "");
}

#[test]
fn a_provider_the_registry_does_not_know_resolves_like_one_with_no_slot() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new();
    let declared = FakeConfiguredProviders::declaring(vec![("local", ConfiguredCredentialSlot::None)]);
    let unknown = FakeConfiguredProviders::empty();

    let with_slot = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref())
        .with_configured_providers(&declared);
    let without_slot = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref())
        .with_configured_providers(&unknown);

    let declared_resolution = block_on(with_slot.resolve_for_provider(
        LoadMode::RefreshIfNeeded,
        configured("local"),
        None,
        &CancelToken::new(),
    ));
    let unknown_resolution = block_on(without_slot.resolve_for_provider(
        LoadMode::RefreshIfNeeded,
        configured("local"),
        None,
        &CancelToken::new(),
    ));

    assert_eq!(declared_resolution, unknown_resolution);
    assert_eq!(unknown.asked(), vec!["local".to_owned()]);
}

#[test]
fn a_configured_route_resolves_nothing_when_no_registry_is_attached() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let env = MapEnvironment::new().with(API_KEY_VARIABLE, "api-key");
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref());

    let resolution = block_on(resolver.resolve_for_provider(
        LoadMode::RefreshIfNeeded,
        configured("custom"),
        None,
        &CancelToken::new(),
    ));

    assert_eq!(resolution, Resolution::default());
}

#[test]
fn a_configured_route_never_walks_the_gateway_precedence_order() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000_000);
    let sessions = session_store(&home, &time);
    block_on(sessions.save_new(&signed_in_session(1_000), &CancelToken::new())).expect("save a signed-in session");
    let secrets = FakeSecretStore::holding("stored-key");
    let issuer = RefreshingIssuer::new();
    let env = MapEnvironment::new()
        .with(OIDC_TOKEN_VARIABLE, "oidc-token")
        .with(API_KEY_VARIABLE, "api-key");
    let registry = FakeConfiguredProviders::declaring(vec![(
        "custom",
        ConfiguredCredentialSlot::Bearer {
            env_var: "CUSTOM_PROVIDER_KEY".to_owned(),
        },
    )]);
    let resolver =
        CredentialResolver::new(&sessions, &secrets, &issuer, &env, time.as_ref()).with_configured_providers(&registry);

    let resolution = block_on(resolver.resolve_for_provider(
        LoadMode::RefreshIfNeeded,
        configured("custom"),
        Some(CredentialSource::AiGatewayApiKey),
        &CancelToken::new(),
    ));

    assert_eq!(resolution, Resolution::default());
    assert!(
        issuer.requests().is_empty(),
        "a configured route resolves from settings and the environment, never from the issuer"
    );
    // Only the key saved for this provider is looked for, never the
    // gateway's stored key.
    assert_eq!(secrets.asked(), vec!["api-key-custom".to_owned()]);
    assert_eq!(resolution.stored_key_status, StoredKeyReadStatus::NotAttempted);
    assert_eq!(resolution.trogonai_login_status, TrogonaiLoginReadStatus::NotAttempted);
}

#[test]
fn a_configured_provider_key_alone_is_not_reported_as_the_gateway() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let registry = custom_bearer_provider();
    let env = MapEnvironment::new().with("CUSTOM_PROVIDER_KEY", "configured-token");
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref())
        .with_configured_providers(&registry);

    let status = block_on(resolver.status_snapshot_for_provider(Some(configured("custom")), None, &CancelToken::new()));

    assert_eq!(status.active_source(), Some(CredentialSource::Configured));
    assert!(!status.gateway_connected());
}

#[test]
fn a_configured_provider_status_still_reports_a_gateway_key_that_exists() {
    let home = MemoryPrivateDir::new();
    let time = FakeTime::at(1_000);
    let sessions = session_store(&home, &time);
    let secrets = NoSecretStore;
    let registry = custom_bearer_provider();
    let env = MapEnvironment::new()
        .with("CUSTOM_PROVIDER_KEY", "configured-token")
        .with(API_KEY_VARIABLE, "api-key");
    let resolver = CredentialResolver::new(&sessions, &secrets, &NoOAuthTransport, &env, time.as_ref())
        .with_configured_providers(&registry);

    let status = block_on(resolver.status_snapshot_for_provider(Some(configured("custom")), None, &CancelToken::new()));

    assert_eq!(status.active_source(), Some(CredentialSource::Configured));
    assert!(status.gateway_connected());
}

fn custom_bearer_provider() -> FakeConfiguredProviders {
    FakeConfiguredProviders::declaring(vec![(
        "custom",
        ConfiguredCredentialSlot::Bearer {
            env_var: "CUSTOM_PROVIDER_KEY".to_owned(),
        },
    )])
}
