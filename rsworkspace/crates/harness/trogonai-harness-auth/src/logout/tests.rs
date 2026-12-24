use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Clock, LeafName, PrivateStore, Timer};
use trogonai_harness_types::{Credential, Profile, UnixMillis};

use super::*;
use crate::secret::SecretBytes;
use crate::session::ISSUER;
use crate::transport::{NoOAuthTransport, Request, Response, TransportError};

/// A clock that does not move, because nothing here waits.
#[derive(Debug, Default)]
struct StoppedTime;

impl Clock for StoppedTime {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH
    }

    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
}

#[async_trait]
impl Timer for StoppedTime {
    async fn sleep(&self, _duration: Duration) {}
}

fn store(home: &Arc<MemoryPrivateDir>) -> SessionStore {
    let time = Arc::new(StoppedTime);
    SessionStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::clone(&time) as Arc<dyn Clock>,
        time as Arc<dyn Timer>,
    )
}

fn session() -> Session {
    Session {
        issuer: ISSUER.to_owned(),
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

/// An issuer that answers discovery and records what it was asked to revoke.
#[derive(Debug)]
struct Issuer {
    revocation_endpoint: Option<&'static str>,
    refuses_revocation: bool,
    revoked: Mutex<Vec<String>>,
}

impl Issuer {
    fn offering_revocation() -> Self {
        Self {
            revocation_endpoint: Some("https://issuer.example/revoke"),
            refuses_revocation: false,
            revoked: Mutex::new(Vec::new()),
        }
    }

    fn without_revocation() -> Self {
        Self {
            revocation_endpoint: None,
            ..Self::offering_revocation()
        }
    }

    fn refusing_revocation() -> Self {
        Self {
            refuses_revocation: true,
            ..Self::offering_revocation()
        }
    }

    fn revoked(&self) -> Vec<String> {
        self.revoked.lock().expect("transport poisoned").clone()
    }

    fn discovery(&self) -> String {
        let revocation = self.revocation_endpoint.map_or(String::new(), |endpoint| {
            format!(r#","revocation_endpoint":"{endpoint}""#)
        });
        format!(
            r#"{{"issuer":"{ISSUER}","device_authorization_endpoint":"https://issuer.example/device","token_endpoint":"https://issuer.example/token"{revocation}}}"#
        )
    }
}

#[async_trait]
impl OAuthTransport for Issuer {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        if request.url.contains("openid-configuration") {
            return Ok(Response::accepted(SecretBytes::from_text(&self.discovery())));
        }
        let payload = request.payload.unwrap_or_default().to_owned();
        self.revoked.lock().expect("transport poisoned").push(payload);
        if self.refuses_revocation {
            return Err(TransportError::Failed("refused".to_owned()));
        }
        Ok(Response::accepted(SecretBytes::from_text("{}")))
    }
}

#[test]
fn signing_out_of_a_machine_that_was_never_signed_in_does_nothing() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);

    let result = block_on(logout(&store, &NoOAuthTransport, &CancelToken::new())).expect("nothing to remove");

    assert_eq!(result, LogoutResult::default());
}

#[test]
fn signing_out_removes_the_session_and_revokes_both_of_its_tokens() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");
    let issuer = Issuer::offering_revocation();

    let result = block_on(logout(&store, &issuer, &CancelToken::new())).expect("a removable session");

    assert!(result.session_deleted);
    assert!(!result.local_durability_failed);
    assert!(!result.remote_revocation_failed);
    assert!(block_on(store.read()).is_none());
    let revoked = issuer.revoked();
    assert_eq!(revoked.len(), 2);
    assert!(revoked[0].contains("token_type_hint=refresh_token"));
    assert!(revoked[1].contains("token_type_hint=access_token"));
}

#[test]
fn an_issuer_that_offers_no_way_to_revoke_leaves_the_tokens_live() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");
    let issuer = Issuer::without_revocation();

    let result = block_on(logout(&store, &issuer, &CancelToken::new())).expect("a removable session");

    assert!(result.session_deleted);
    assert!(result.remote_revocation_failed);
    assert!(issuer.revoked().is_empty());
}

#[test]
fn an_issuer_that_refuses_the_first_token_is_still_asked_about_the_second() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");
    let issuer = Issuer::refusing_revocation();

    let result = block_on(logout(&store, &issuer, &CancelToken::new())).expect("a removable session");

    assert!(result.session_deleted);
    assert!(result.remote_revocation_failed);
    assert_eq!(issuer.revoked().len(), 2);
}

#[test]
fn a_file_that_is_not_a_session_is_removed_and_there_is_nothing_to_revoke() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");
    let profile = block_on(home.open_child_dir(&LeafName::new(Profile::DIR_NAME).expect("one name")))
        .expect("an open home")
        .expect("the profile directory");
    block_on(
        PrivateStore::new(profile).replace(&LeafName::new(Profile::AUTH_FILE).expect("one name"), b"not a session"),
    )
    .expect("a writable profile");
    let issuer = Issuer::offering_revocation();

    let result = block_on(logout(&store, &issuer, &CancelToken::new())).expect("a removable session");

    assert!(result.session_deleted);
    assert!(!result.remote_revocation_failed);
    assert!(issuer.revoked().is_empty());
}
