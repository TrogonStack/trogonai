//! In-memory ports. They back the tests and a single-process development
//! run. They lose their contents with the process, which a production
//! adapter must not.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use futures::FutureExt;
use futures::future::BoxFuture;
use trogon_agent_vault_domain::domain::{
    AttemptId, ItemId, Money, PrincipalId, ProfileId, ProjectId, SecretRef, SecretVersion,
};

use crate::plaintext::{CaptureHandle, Plaintext};
use crate::ports::{IntentStore, PortError, Profile, ProfileStore, ProjectAdministration, VaultSecretStore};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Default)]
struct SecretState {
    versions: BTreeMap<String, Vec<String>>,
    fail_writes: Option<PortError>,
    fail_destroys: Option<PortError>,
    destroyed: Vec<String>,
}

/// A Secret Store held in memory, with failure injection and inspection for
/// tests. The inspection methods are why the values are readable here; a real
/// store has no such door.
#[derive(Clone, Default)]
pub struct InMemorySecretStore {
    state: Arc<Mutex<SecretState>>,
}

impl InMemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes every write fail with `error` until cleared with `None`.
    pub fn fail_writes(&self, error: Option<PortError>) {
        lock(&self.state).fail_writes = error;
    }

    /// Makes every destroy fail with `error` until cleared with `None`.
    pub fn fail_destroys(&self, error: Option<PortError>) {
        lock(&self.state).fail_destroys = error;
    }

    pub fn version_count(&self, secret_ref: &SecretRef) -> usize {
        lock(&self.state).versions.get(secret_ref.as_str()).map_or(0, Vec::len)
    }

    /// Whether `value` is the latest version stored under `secret_ref`.
    pub fn holds_latest(&self, secret_ref: &SecretRef, value: &str) -> bool {
        lock(&self.state)
            .versions
            .get(secret_ref.as_str())
            .and_then(|versions| versions.last())
            .is_some_and(|latest| latest == value)
    }

    pub fn live_secret_count(&self) -> usize {
        lock(&self.state).versions.len()
    }

    pub fn destroyed(&self) -> Vec<String> {
        lock(&self.state).destroyed.clone()
    }
}

fn version(number: usize) -> Result<SecretVersion, PortError> {
    u32::try_from(number)
        .ok()
        .and_then(|number| SecretVersion::new(number).ok())
        .ok_or_else(|| PortError::Rejected("secret version out of range".to_owned()))
}

impl VaultSecretStore for InMemorySecretStore {
    fn write_new<'a>(
        &'a self,
        item_id: &'a ItemId,
        value: &'a Plaintext,
    ) -> BoxFuture<'a, Result<(SecretRef, SecretVersion), PortError>> {
        async move {
            let mut state = lock(&self.state);
            if let Some(error) = state.fail_writes.clone() {
                return Err(error);
            }
            let secret_ref = SecretRef::parse(format!("secret:{item_id}"))
                .map_err(|error| PortError::Rejected(error.to_string()))?;
            let versions = state.versions.entry(secret_ref.as_str().to_owned()).or_default();
            if versions.is_empty() {
                versions.push(value.expose().to_owned());
            }
            Ok((secret_ref, version(1)?))
        }
        .boxed()
    }

    fn write_version<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
        value: &'a Plaintext,
    ) -> BoxFuture<'a, Result<SecretVersion, PortError>> {
        async move {
            let mut state = lock(&self.state);
            if let Some(error) = state.fail_writes.clone() {
                return Err(error);
            }
            let versions = state
                .versions
                .get_mut(secret_ref.as_str())
                .ok_or_else(|| PortError::Rejected("unknown secret".to_owned()))?;
            versions.push(value.expose().to_owned());
            version(versions.len())
        }
        .boxed()
    }

    fn destroy<'a>(&'a self, secret_ref: &'a SecretRef) -> BoxFuture<'a, Result<(), PortError>> {
        async move {
            let mut state = lock(&self.state);
            if let Some(error) = state.fail_destroys.clone() {
                return Err(error);
            }
            if state.versions.remove(secret_ref.as_str()).is_some() {
                state.destroyed.push(secret_ref.as_str().to_owned());
            }
            Ok(())
        }
        .boxed()
    }
}

#[derive(Clone, Default)]
pub struct InMemoryProfileStore {
    profiles: Arc<Mutex<HashMap<String, Profile>>>,
    fail_puts: Arc<Mutex<Option<PortError>>>,
}

impl InMemoryProfileStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fail_puts(&self, error: Option<PortError>) {
        *lock(&self.fail_puts) = error;
    }

    pub fn len(&self) -> usize {
        lock(&self.profiles).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn find(&self, profile_id: &ProfileId) -> Option<Profile> {
        lock(&self.profiles).get(profile_id.as_str()).cloned()
    }
}

impl ProfileStore for InMemoryProfileStore {
    fn put<'a>(&'a self, profile_id: &'a ProfileId, profile: Profile) -> BoxFuture<'a, Result<(), PortError>> {
        async move {
            if let Some(error) = lock(&self.fail_puts).clone() {
                return Err(error);
            }
            lock(&self.profiles).insert(profile_id.as_str().to_owned(), profile);
            Ok(())
        }
        .boxed()
    }

    fn get<'a>(&'a self, profile_id: &'a ProfileId) -> BoxFuture<'a, Result<Option<Profile>, PortError>> {
        async move { Ok(self.find(profile_id)) }.boxed()
    }

    fn delete<'a>(&'a self, profile_id: &'a ProfileId) -> BoxFuture<'a, Result<(), PortError>> {
        async move {
            lock(&self.profiles).remove(profile_id.as_str());
            Ok(())
        }
        .boxed()
    }
}

#[derive(Clone, Default)]
pub struct InMemoryProjectAdministration {
    administrators: Arc<Mutex<BTreeSet<(String, String)>>>,
}

impl InMemoryProjectAdministration {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn appoint(&self, project_id: &ProjectId, principal: &PrincipalId) {
        lock(&self.administrators).insert((project_id.as_str().to_owned(), principal.as_str().to_owned()));
    }
}

impl ProjectAdministration for InMemoryProjectAdministration {
    fn is_administrator<'a>(
        &'a self,
        project_id: &'a ProjectId,
        principal: &'a PrincipalId,
    ) -> BoxFuture<'a, Result<bool, PortError>> {
        async move {
            Ok(lock(&self.administrators).contains(&(project_id.as_str().to_owned(), principal.as_str().to_owned())))
        }
        .boxed()
    }
}

#[derive(Default)]
struct IntentState {
    captures: HashMap<String, CaptureHandle>,
    charges: HashMap<String, Money>,
}

/// Capture handles and charge amounts, in memory. A restart loses them, which
/// leaves a reserved card waiting until its owner destroys it.
#[derive(Clone, Default)]
pub struct InMemoryIntentStore {
    state: Arc<Mutex<IntentState>>,
}

impl InMemoryIntentStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn capture_count(&self) -> usize {
        lock(&self.state).captures.len()
    }
}

impl IntentStore for InMemoryIntentStore {
    fn put_capture<'a>(&'a self, item_id: &'a ItemId, handle: CaptureHandle) -> BoxFuture<'a, Result<(), PortError>> {
        async move {
            lock(&self.state).captures.insert(item_id.as_str().to_owned(), handle);
            Ok(())
        }
        .boxed()
    }

    fn capture<'a>(&'a self, item_id: &'a ItemId) -> BoxFuture<'a, Result<Option<CaptureHandle>, PortError>> {
        async move { Ok(lock(&self.state).captures.get(item_id.as_str()).cloned()) }.boxed()
    }

    fn forget_capture<'a>(&'a self, item_id: &'a ItemId) -> BoxFuture<'a, Result<(), PortError>> {
        async move {
            lock(&self.state).captures.remove(item_id.as_str());
            Ok(())
        }
        .boxed()
    }

    fn put_charge<'a>(&'a self, attempt_id: &'a AttemptId, amount: Money) -> BoxFuture<'a, Result<(), PortError>> {
        async move {
            lock(&self.state).charges.insert(attempt_id.as_str().to_owned(), amount);
            Ok(())
        }
        .boxed()
    }

    fn charge<'a>(&'a self, attempt_id: &'a AttemptId) -> BoxFuture<'a, Result<Option<Money>, PortError>> {
        async move { Ok(lock(&self.state).charges.get(attempt_id.as_str()).cloned()) }.boxed()
    }
}

/// A fresh set of in-memory ports and a handle to each, so a test can both
/// inject failures and inspect what was stored.
#[derive(Clone, Default)]
pub struct InMemoryPorts {
    pub secrets: InMemorySecretStore,
    pub profiles: InMemoryProfileStore,
    pub admins: InMemoryProjectAdministration,
    pub intents: InMemoryIntentStore,
}

impl InMemoryPorts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ports(&self) -> crate::service::Ports {
        crate::service::Ports {
            secrets: Arc::new(self.secrets.clone()),
            profiles: Arc::new(self.profiles.clone()),
            admins: Arc::new(self.admins.clone()),
            intents: Arc::new(self.intents.clone()),
        }
    }
}
