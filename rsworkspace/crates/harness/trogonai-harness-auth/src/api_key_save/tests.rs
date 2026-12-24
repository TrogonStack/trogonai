use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{Clock, MapEnvironment, SecretError, SecretStore, Timer};

use super::*;
use crate::session_store::SessionStore;
use crate::transport::NoOAuthTransport;

struct Stopped;

impl Clock for Stopped {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(1_000)
    }

    fn elapsed(&self) -> Duration {
        Duration::from_millis(1_000)
    }
}

#[async_trait]
impl Timer for Stopped {
    async fn sleep(&self, _duration: Duration) {}
}

/// A store that keeps whatever it is handed, unless it is told to refuse.
#[derive(Default)]
struct WritableStore {
    held: Mutex<Option<String>>,
    refuses: bool,
}

impl WritableStore {
    fn refusing() -> Self {
        Self {
            refuses: true,
            ..Self::default()
        }
    }

    fn held(&self) -> Option<String> {
        self.held.lock().expect("no test panics holding this").clone()
    }
}

#[async_trait]
impl SecretStore for WritableStore {
    fn backend_label(&self) -> &str {
        "test credential store"
    }

    async fn load(&self, _key: &str) -> Result<Option<String>, SecretError> {
        Ok(self.held())
    }

    async fn store(&self, _key: &str, value: &str) -> Result<(), SecretError> {
        if self.refuses {
            return Err(SecretError::WriteFailed("a full disk".into()));
        }
        *self.held.lock().expect("no test panics holding this") = Some(value.to_owned());
        Ok(())
    }

    async fn delete(&self, _key: &str) -> Result<(), SecretError> {
        Ok(())
    }
}

/// A store that takes a write and then has nothing to hand back.
#[derive(Default)]
struct ForgetfulStore;

#[async_trait]
impl SecretStore for ForgetfulStore {
    fn backend_label(&self) -> &str {
        "test credential store"
    }

    async fn load(&self, _key: &str) -> Result<Option<String>, SecretError> {
        Ok(None)
    }

    async fn store(&self, _key: &str, _value: &str) -> Result<(), SecretError> {
        Ok(())
    }

    async fn delete(&self, _key: &str) -> Result<(), SecretError> {
        Ok(())
    }
}

struct FixedVerdict(ApiKeyVerdict);

#[async_trait]
impl ApiKeyValidator for FixedVerdict {
    async fn validate(&self, _api_key: &Credential) -> ApiKeyVerdict {
        self.0
    }
}

/// A validator that records every key it was asked about.
#[derive(Default)]
struct CountingValidator {
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl ApiKeyValidator for CountingValidator {
    async fn validate(&self, api_key: &Credential) -> ApiKeyVerdict {
        self.asked
            .lock()
            .expect("no test panics holding this")
            .push(api_key.expose().to_owned());
        ApiKeyVerdict::Accepted
    }
}

fn sessions(home: &Arc<MemoryPrivateDir>) -> SessionStore {
    SessionStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::new(Stopped) as Arc<dyn Clock>,
        Arc::new(Stopped) as Arc<dyn Timer>,
    )
}

fn key(value: &str) -> Credential {
    Credential::new(value).expect("a non-empty key")
}

fn save(validator: &dyn ApiKeyValidator, secrets: &dyn SecretStore) -> SaveOutcome {
    let home = MemoryPrivateDir::new();
    let sessions = sessions(&home);
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, secrets, &NoOAuthTransport, &env, &Stopped);
    block_on(save_api_key(
        validator,
        &resolver,
        &key("sk-typed"),
        &CancelToken::new(),
    ))
}

#[test]
fn a_key_that_checks_out_is_stored_and_read_back_out_of_the_store() {
    let validator = CountingValidator::default();
    let secrets = WritableStore::default();

    let outcome = save(&validator, &secrets);

    let SaveOutcome::Loaded(credential) = outcome else {
        panic!("a key the store took comes back loaded, got {outcome:?}");
    };
    assert_eq!(credential.source, CredentialSource::StoredKey);
    assert_eq!(credential.token.expose(), "sk-typed");
    assert_eq!(secrets.held().as_deref(), Some("sk-typed"));
    assert_eq!(
        validator.asked.lock().expect("no test panics holding this").as_slice(),
        ["sk-typed"]
    );
}

#[test]
fn a_key_nobody_would_vouch_for_is_never_written() {
    let secrets = WritableStore::default();

    let outcome = save(&FixedVerdict(ApiKeyVerdict::Refused), &secrets);

    assert_eq!(outcome, SaveOutcome::GatewayRefused);
    assert_eq!(
        secrets.held(),
        None,
        "a refused key must not be left behind for the next session to find"
    );
}

#[test]
fn a_key_nobody_could_check_is_not_a_key_that_failed() {
    let secrets = WritableStore::default();

    let outcome = save(&FixedVerdict(ApiKeyVerdict::Unavailable), &secrets);

    assert_eq!(outcome, SaveOutcome::GatewayUnavailable);
    assert_eq!(secrets.held(), None);
}

#[test]
fn a_store_that_would_not_take_the_key_is_reported_rather_than_assumed() {
    let outcome = save(&FixedVerdict(ApiKeyVerdict::Accepted), &WritableStore::refusing());

    assert_eq!(outcome, SaveOutcome::StoreFailed);
}

#[test]
fn a_write_the_read_cannot_find_is_not_a_saved_key() {
    let outcome = save(&FixedVerdict(ApiKeyVerdict::Accepted), &ForgetfulStore);

    assert_eq!(
        outcome,
        SaveOutcome::ReloadFailed,
        "believing a key is saved that cannot be read back fails every later request"
    );
}

#[test]
fn what_the_caller_shows_depends_on_whether_the_key_was_taken_up() {
    let loaded = SaveOutcome::Loaded(Box::new(SelectedCredential::new(
        key("sk-typed"),
        CredentialSource::StoredKey,
    )));

    assert_eq!(loaded.to_result(true), SaveResult::Saved { adopted: true });
    assert_eq!(loaded.to_result(false), SaveResult::Saved { adopted: false });
    assert_eq!(
        SaveOutcome::StoreFailed.to_result(true),
        SaveResult::StoreFailed,
        "adopting nothing cannot turn a failure into a save"
    );
}
