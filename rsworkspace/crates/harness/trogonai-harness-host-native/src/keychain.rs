//! The credential trogonai keeps for one person, in the macOS Keychain.
//!
//! Three programs, because one cannot do all three jobs. A read is
//! `security find-generic-password`, whose answer arrives on stdout. A write
//! cannot be, because `security add-generic-password -w` insists on prompting
//! for the value twice on a terminal, so the write drives it through `expect`
//! with the value on stdin: a secret in argv is a secret in every process
//! listing on the machine. The aggregate credential store that MCP keeps is
//! larger than that prompt's 128-byte buffer, so it goes through the Security
//! framework the long way round, as a JavaScript program handed to `osascript`,
//! with the bytes still on stdin and only the account and service in argv.
//!
//! Which backend a binary installs is a line in the binary rather than a
//! compile-time branch here, so [`available`] is the question the assembler asks
//! and this type does not ask again. A [`Keychain`] that exists is a keychain
//! that was chosen.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::{
    Command, Environment, ExitStatus, ProcessSpawn, SecretError, SecretStore, SecretStorePresence, Tracer, trace_log,
};
use trogonai_harness_types::{Credential, Profile};

use crate::secrets::{DISABLE_VARIABLE, trim_line_endings};

mod constants;
use constants::{
    ABSENT_MARKER, ACCOUNT_VARIABLE, DELETED_MARKER, EXPECT_PROGRAM, ID_PROGRAM, MAX_ACCOUNT_BYTES,
    MCP_KEYCHAIN_SCRIPT, NOT_FOUND_MARKER, OSASCRIPT_PROGRAM, SECURITY_PROGRAM, STORE_VALUE_SCRIPT, TRACE_SCOPE,
};
pub use constants::{
    BACKEND_LABEL, KEYCHAIN_TIMEOUT, MAX_MCP_CREDENTIALS_BYTES, MAX_OAUTH_SESSION_BYTES, MCP_CREDENTIALS_SERVICE_NAME,
    OAUTH_SESSION_SERVICE_NAME, PROVIDER_KEY_SERVICE_PREFIX, SERVICE_NAME,
};

/// Whether this machine has a Keychain to reach.
#[must_use]
pub const fn available() -> bool {
    cfg!(target_os = "macos")
}

/// A Keychain operation that did not happen.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeychainError {
    /// Nothing names the account to look the item up under.
    #[error("no account name to look a credential up under")]
    AccountUnknown,
    /// Nothing is stored under that account and service.
    #[error("no credential is stored under that service")]
    ItemNotFound,
    /// The item exists but could not be read.
    #[error("keychain read failed: {0}")]
    ReadFailed(String),
    /// The item could not be written.
    #[error("keychain write failed: {0}")]
    WriteFailed(String),
    /// The item could not be removed.
    #[error("keychain delete failed: {0}")]
    DeleteFailed(String),
}

/// The account a Keychain item is filed under.
///
/// Bounded on the way in rather than where it is spliced into an argv, so the
/// one place that has to know the limit is the one place that can still refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountName(String);

impl AccountName {
    /// The account of that name, if it is a name at all.
    ///
    /// # Errors
    ///
    /// An empty or oversized account name returns [`KeychainError::AccountUnknown`].
    pub fn new(raw: &str) -> Result<Self, KeychainError> {
        if raw.is_empty() || raw.len() > MAX_ACCOUNT_BYTES {
            return Err(KeychainError::AccountUnknown);
        }
        Ok(Self(raw.to_owned()))
    }

    /// The name itself.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for AccountName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Credentials kept in the macOS Keychain.
pub struct Keychain {
    spawn: Arc<dyn ProcessSpawn>,
    env: Arc<dyn Environment>,
    tracer: Tracer,
}

impl std::fmt::Debug for Keychain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keychain").finish_non_exhaustive()
    }
}

impl Keychain {
    /// The Keychain, reached through this spawner.
    #[must_use]
    pub fn new(spawn: Arc<dyn ProcessSpawn>, env: Arc<dyn Environment>, tracer: Tracer) -> Self {
        Self { spawn, env, tracer }
    }

    /// The account every item is filed under.
    ///
    /// `USER` stays authoritative when it names one, because it is the only way
    /// to target an account other than the one this process is running as.
    /// Editors that launch an ACP client hand it a thinner environment than a
    /// shell does, so when nothing names an account the operating system is
    /// asked rather than the read failing.
    ///
    /// # Errors
    ///
    /// Returns [`KeychainError::AccountUnknown`] when neither answers.
    pub async fn account(&self) -> Result<AccountName, KeychainError> {
        if let Some(named) = self.env.var(ACCOUNT_VARIABLE)
            && let Ok(account) = AccountName::new(&named)
        {
            return Ok(account);
        }
        match self.os_account().await {
            Some(account) => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "account resolved from os; step=env unavailable"
                );
                Ok(account)
            }
            None => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "account failed step=resolve err=AccountUnknown"
                );
                Err(KeychainError::AccountUnknown)
            }
        }
    }

    /// The account this process is running as, asked of the platform.
    ///
    /// `id -un` is the same lookup against the same database, through the seam every other operation here already goes through.
    async fn os_account(&self) -> Option<AccountName> {
        let asked = Command::new(ID_PROGRAM).arg("-un");
        let answer = self.spawn.run(asked).await.ok()?;
        if !answer.status.is_success() {
            return None;
        }
        let name = std::str::from_utf8(trim_line_endings(&answer.stdout)).ok()?;
        AccountName::new(name).ok()
    }

    /// The value stored under a service, or `None` when it is stored empty.
    ///
    /// # Errors
    ///
    /// Returns [`KeychainError::ItemNotFound`] when nothing is stored at all,
    /// which is a different answer from an item holding nothing, and
    /// [`KeychainError::ReadFailed`] when the lookup itself did not work.
    pub async fn read_service(&self, service: &str) -> Result<Option<Credential>, KeychainError> {
        let account = self.account().await?;
        let asked = Command::new(SECURITY_PROGRAM)
            .arg("find-generic-password")
            .arg("-a")
            .arg(account.as_str())
            .arg("-s")
            .arg(service)
            .arg("-w");
        let mut answer = self.spawn.run(asked).await.map_err(|error| {
            self.read_failed("spawn", &error.to_string());
            KeychainError::ReadFailed(format!("step=spawn err={error}"))
        })?;
        if !answer.status.is_success() {
            scrub(&mut answer.stdout);
            if contains(&answer.stderr, NOT_FOUND_MARKER.as_bytes()) {
                self.read_failed("lookup", "KeychainItemNotFound");
                return Err(KeychainError::ItemNotFound);
            }
            self.read_failed("lookup", "KeychainReadFailed");
            return Err(KeychainError::ReadFailed("step=lookup".to_owned()));
        }

        let kept = credential_from(trim_line_endings(&answer.stdout));
        scrub(&mut answer.stdout);
        kept.transpose()
            .map_err(|_| KeychainError::ReadFailed("step=decode err=InvalidUtf8".to_owned()))
    }

    /// Stores a value under a service, replacing whatever was there.
    ///
    /// # Errors
    ///
    /// Returns [`KeychainError::WriteFailed`] when the bridge could not be
    /// started, could not be fed, or ended badly.
    pub async fn write_service(&self, service: &str, value: &str) -> Result<(), KeychainError> {
        if value.is_empty() {
            return Err(self.write_failed("value", "EmptyValue"));
        }
        let account = self.account().await?;
        let mut asked = Command::new(EXPECT_PROGRAM).arg("-c").arg(STORE_VALUE_SCRIPT);
        asked.stdin = Some(store_value_input(&account, service, value));

        let answer = self
            .spawn
            .run(asked)
            .await
            .map_err(|error| self.write_failed("spawn", &error.to_string()))?;
        if answer.status.is_success() {
            return Ok(());
        }
        Err(self.write_failed("exit", &status_name(answer.status)))
    }

    /// Removes the item stored under a service, reporting whether one was there.
    ///
    /// # Errors
    ///
    /// Returns [`KeychainError::DeleteFailed`] when the removal itself failed,
    /// which is distinct from there having been nothing to remove.
    pub async fn remove_service(&self, service: &str) -> Result<bool, KeychainError> {
        let account = self.account().await?;
        let asked = Command::new(SECURITY_PROGRAM)
            .arg("delete-generic-password")
            .arg("-a")
            .arg(account.as_str())
            .arg("-s")
            .arg(service);
        let answer = self.spawn.run(asked).await.map_err(|error| {
            self.delete_failed("spawn", &error.to_string());
            KeychainError::DeleteFailed(format!("step=spawn err={error}"))
        })?;
        if answer.status.is_success() {
            return Ok(true);
        }
        if contains(&answer.stderr, NOT_FOUND_MARKER.as_bytes()) {
            return Ok(false);
        }
        self.delete_failed("remove", &status_name(answer.status));
        Err(KeychainError::DeleteFailed("step=remove".to_owned()))
    }

    /// The command that asks macOS to collect the gateway credential itself.
    ///
    /// # Errors
    ///
    /// Returns [`KeychainError::AccountUnknown`] when there is no account to
    /// file the item under.
    pub async fn interactive_store_command(&self) -> Result<Command, KeychainError> {
        let account = self.account().await?;
        Ok(Command::new(SECURITY_PROGRAM)
            .arg("add-generic-password")
            .arg("-a")
            .arg(account.as_str())
            .arg("-s")
            .arg(SERVICE_NAME)
            .arg("-U")
            .arg("-w"))
    }

    /// Whether the user's default Keychain is available to reach.
    ///
    /// # Errors
    ///
    /// Returns [`KeychainError::ReadFailed`] when the probe itself failed rather
    /// than reporting the Keychain is absent.
    pub async fn user_default_keychain_available(&self) -> Result<bool, KeychainError> {
        if !available() {
            return Ok(false);
        }
        let asked = Command::new(SECURITY_PROGRAM)
            .arg("default-keychain")
            .arg("-d")
            .arg("user")
            .timeout(KEYCHAIN_TIMEOUT);
        let answer = self.spawn.run(asked).await.map_err(|error| {
            trace_log!(self.tracer, TRACE_SCOPE, "availability failed step=spawn err={error}");
            KeychainError::ReadFailed(format!("step=spawn err={error}"))
        })?;
        match answer.status {
            ExitStatus::Code(0) => Ok(true),
            ExitStatus::Code(code) => {
                trace_log!(self.tracer, TRACE_SCOPE, "availability unavailable exit_code={code}");
                Ok(false)
            }
            status => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "availability failed step=default term={}",
                    status_name(status)
                );
                Err(KeychainError::ReadFailed("step=default".to_owned()))
            }
        }
    }

    /// Whether the gateway credential is stored, without reading its bytes.
    ///
    /// # Errors
    ///
    /// Returns [`KeychainError::ReadFailed`] when presence could not be
    /// determined, which callers treat as [`SecretStorePresence::Unavailable`].
    pub async fn contains(&self) -> Result<SecretStorePresence, KeychainError> {
        self.service_presence(SERVICE_NAME).await
    }

    /// Whether an OAuth session is stored, without reading its bytes.
    pub async fn oauth_session_presence(&self) -> Result<SecretStorePresence, KeychainError> {
        self.service_presence(OAUTH_SESSION_SERVICE_NAME).await
    }

    /// The OAuth session blob, or `None` when there is not one yet.
    pub async fn load_oauth_session(&self) -> Result<Option<Credential>, KeychainError> {
        self.load_framework_value(OAUTH_SESSION_SERVICE_NAME, MAX_OAUTH_SESSION_BYTES)
            .await
    }

    /// The MCP credential store, or `None` when there is not one yet.
    ///
    /// # Errors
    ///
    /// Returns [`KeychainError::ReadFailed`] when the store is there but could
    /// not be read, including when it has grown past
    /// [`MAX_MCP_CREDENTIALS_BYTES`].
    pub async fn load_mcp_credentials(&self) -> Result<Option<Credential>, KeychainError> {
        self.load_framework_value(MCP_CREDENTIALS_SERVICE_NAME, MAX_MCP_CREDENTIALS_BYTES)
            .await
    }

    /// Replaces the OAuth session blob.
    pub async fn store_oauth_session(&self, value: &[u8]) -> Result<(), KeychainError> {
        self.store_framework_value(OAUTH_SESSION_SERVICE_NAME, value, MAX_OAUTH_SESSION_BYTES)
            .await
    }

    /// Replaces the MCP credential store.
    ///
    /// # Errors
    ///
    /// Returns [`KeychainError::WriteFailed`] for a store that is empty or over
    /// [`MAX_MCP_CREDENTIALS_BYTES`], and for a write that did not land.
    pub async fn store_mcp_credentials(&self, value: &[u8]) -> Result<(), KeychainError> {
        self.store_framework_value(MCP_CREDENTIALS_SERVICE_NAME, value, MAX_MCP_CREDENTIALS_BYTES)
            .await
    }

    /// Removes the OAuth session, reporting whether there was one.
    pub async fn delete_oauth_session(&self) -> Result<bool, KeychainError> {
        self.delete_framework_value(OAUTH_SESSION_SERVICE_NAME).await
    }

    /// Removes the MCP credential store, reporting whether there was one.
    ///
    /// # Errors
    ///
    /// Returns [`KeychainError::DeleteFailed`] when the removal failed or the
    /// script answered with something other than the two markers it defines.
    pub async fn delete_mcp_credentials(&self) -> Result<bool, KeychainError> {
        self.delete_framework_value(MCP_CREDENTIALS_SERVICE_NAME).await
    }

    /// Whether an item exists under a service, without reading its bytes.
    async fn service_presence(&self, service: &str) -> Result<SecretStorePresence, KeychainError> {
        if !available() {
            return Ok(SecretStorePresence::Missing);
        }
        let asked = self.framework_command("presence", service).await?;
        let answer = self.spawn.run(asked).await.map_err(|error| {
            self.read_failed("native", &error.to_string());
            KeychainError::ReadFailed(format!("step=native err={error}"))
        })?;
        if !answer.status.is_success() {
            self.read_failed("native", &status_name(answer.status));
            return Err(KeychainError::ReadFailed("step=native".to_owned()));
        }
        match trim_line_endings(&answer.stdout) {
            b"present" => Ok(SecretStorePresence::Present),
            b"missing" => Ok(SecretStorePresence::Missing),
            _ => Err(KeychainError::ReadFailed("step=marker".to_owned())),
        }
    }

    /// A value stored under a service through the Security framework script.
    async fn load_framework_value(&self, service: &str, max_bytes: usize) -> Result<Option<Credential>, KeychainError> {
        let asked = self.framework_command("load", service).await?;
        let mut answer = self.spawn.run(asked).await.map_err(|error| {
            self.read_failed("native", &error.to_string());
            KeychainError::ReadFailed(format!("step=native err={error}"))
        })?;
        if !answer.status.is_success() {
            scrub(&mut answer.stdout);
            self.read_failed("native", &status_name(answer.status));
            return Err(KeychainError::ReadFailed("step=native".to_owned()));
        }
        if answer.stdout.is_empty() {
            return Err(KeychainError::ItemNotFound);
        }
        if answer.stdout.len() > max_bytes {
            scrub(&mut answer.stdout);
            self.read_failed("native", "OversizeStore");
            return Err(KeychainError::ReadFailed("step=native".to_owned()));
        }
        let kept = credential_from(&answer.stdout);
        scrub(&mut answer.stdout);
        kept.transpose()
            .map_err(|_| KeychainError::ReadFailed("step=decode err=InvalidUtf8".to_owned()))
    }

    async fn store_framework_value(&self, service: &str, value: &[u8], max_bytes: usize) -> Result<(), KeychainError> {
        if value.is_empty() || value.len() > max_bytes {
            return Err(self.write_failed("value", "UnstorableSize"));
        }
        let mut asked = self.framework_command("store", service).await?;
        asked.stdin = Some(value.to_vec());
        let answer = self
            .spawn
            .run(asked)
            .await
            .map_err(|error| self.write_failed("native_spawn", &error.to_string()))?;
        if answer.status.is_success() {
            return Ok(());
        }
        Err(self.write_failed("native_exit", &status_name(answer.status)))
    }

    async fn delete_framework_value(&self, service: &str) -> Result<bool, KeychainError> {
        let asked = self.framework_command("delete", service).await?;
        let answer = self.spawn.run(asked).await.map_err(|error| {
            self.delete_failed("native", &error.to_string());
            KeychainError::DeleteFailed(format!("step=native err={error}"))
        })?;
        if !answer.status.is_success() {
            self.delete_failed("native", &status_name(answer.status));
            return Err(KeychainError::DeleteFailed("step=native".to_owned()));
        }
        match trim_line_endings(&answer.stdout) {
            DELETED_MARKER => Ok(true),
            ABSENT_MARKER => Ok(false),
            _ => Err(KeychainError::DeleteFailed("step=marker".to_owned())),
        }
    }

    /// One operation of the Security framework script, addressed at a service.
    async fn framework_command(&self, operation: &str, service: &str) -> Result<Command, KeychainError> {
        let account = self.account().await?;
        Ok(Command::new(OSASCRIPT_PROGRAM)
            .arg("-l")
            .arg("JavaScript")
            .arg("-e")
            .arg(MCP_KEYCHAIN_SCRIPT)
            .arg(operation)
            .arg(account.as_str())
            .arg(service)
            .timeout(KEYCHAIN_TIMEOUT))
    }

    fn read_failed(&self, step: &str, error: &str) {
        trace_log!(self.tracer, TRACE_SCOPE, "load failed step={step} err={error}");
    }

    fn write_failed(&self, step: &str, error: &str) -> KeychainError {
        trace_log!(self.tracer, TRACE_SCOPE, "store failed step={step} err={error}");
        KeychainError::WriteFailed(format!("step={step} err={error}"))
    }

    fn delete_failed(&self, step: &str, error: &str) {
        trace_log!(self.tracer, TRACE_SCOPE, "delete failed step={step} err={error}");
    }
}

#[async_trait]
impl SecretStore for Keychain {
    fn backend_label(&self) -> &str {
        BACKEND_LABEL
    }

    fn is_disabled(&self) -> bool {
        self.env
            .var(DISABLE_VARIABLE)
            .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
    }

    async fn load(&self, key: &str) -> Result<Option<String>, SecretError> {
        let found = match route_for(key) {
            Some(Route::GenericPassword(service)) => self.read_service(&service).await,
            Some(Route::McpStore) => self.load_mcp_credentials().await,
            None => {
                self.read_failed("key", "UnknownCredential");
                return Err(SecretError::Unreadable);
            }
        };
        match found {
            Ok(found) => Ok(found.map(|credential| credential.expose().to_owned())),
            Err(KeychainError::ItemNotFound) => Ok(None),
            Err(_) => Err(SecretError::Unreadable),
        }
    }

    async fn store(&self, key: &str, value: &str) -> Result<(), SecretError> {
        if value.is_empty() {
            return Err(SecretError::WriteFailed(
                "an empty value is not a credential".to_owned(),
            ));
        }
        match route_for(key) {
            Some(Route::GenericPassword(service)) => self
                .write_service(&service, value)
                .await
                .map_err(|error| SecretError::WriteFailed(error.to_string())),
            Some(Route::McpStore) => self
                .store_mcp_credentials(value.as_bytes())
                .await
                .map_err(|error| SecretError::WriteFailed(error.to_string())),
            None => Err(SecretError::WriteFailed(
                "no keychain service holds that credential".to_owned(),
            )),
        }
    }

    async fn delete(&self, key: &str) -> Result<(), SecretError> {
        let removed = match route_for(key) {
            Some(Route::GenericPassword(service)) => self.remove_service(&service).await,
            Some(Route::McpStore) => self.delete_mcp_credentials().await,
            None => {
                return Err(SecretError::WriteFailed(
                    "no keychain service holds that credential".to_owned(),
                ));
            }
        };
        match removed {
            Ok(_) => Ok(()),
            Err(error) => Err(SecretError::WriteFailed(error.to_string())),
        }
    }

    async fn store_interactive(&self, key: &str) -> Result<bool, SecretError> {
        // The interactive prompt is the gateway key's own; any other key is
        // collected by the caller and stored through `store`.
        if key != Profile::API_KEY_FILE {
            return Ok(false);
        }
        let asked = self
            .interactive_store_command()
            .await
            .map_err(|error| SecretError::WriteFailed(error.to_string()))?;
        match self.spawn.run_attached(asked).await {
            None => Ok(false),
            Some(Err(error)) => Err(SecretError::WriteFailed(format!("step=interactive_spawn err={error}"))),
            Some(Ok(status)) if status.is_success() => Ok(true),
            Some(Ok(status)) => Err(SecretError::WriteFailed(format!(
                "step=interactive_exit err={}",
                status_name(status)
            ))),
        }
    }
}

/// How a named credential is reached in the keychain.
///
/// A store that is asked which credential can hold both, and a name it does not recognise is
/// refused rather than turned into a service that nothing writes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Route {
    /// A generic password kept under a service name.
    GenericPassword(std::borrow::Cow<'static, str>),
    /// The MCP credential store, reached through the framework script.
    McpStore,
}

/// Which route a named credential travels, or nothing for a name that has none.
fn route_for(key: &str) -> Option<Route> {
    match key {
        Profile::API_KEY_FILE => Some(Route::GenericPassword(SERVICE_NAME.into())),
        Profile::MCP_CREDENTIALS_FILE => Some(Route::McpStore),
        // A configured provider's saved key gets a service of its own, named
        // for the provider, so one provider's key is never read as another's.
        _ => key
            .strip_prefix(Profile::PROVIDER_API_KEY_PREFIX)
            .filter(|provider| {
                !provider.is_empty()
                    && provider.len() <= 64
                    && provider
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            })
            .map(|provider| Route::GenericPassword(format!("{PROVIDER_KEY_SERVICE_PREFIX}{provider}").into())),
    }
}

/// What the bridge reads off stdin: three lengths, then the three values.
fn store_value_input(account: &AccountName, service: &str, value: &str) -> Vec<u8> {
    let account = account.as_str().as_bytes();
    let service = service.as_bytes();
    let value = value.as_bytes();
    let header = format!("{}\n{}\n{}\n", account.len(), service.len(), value.len());
    let mut input = Vec::with_capacity(header.len() + account.len() + service.len() + value.len());
    input.extend_from_slice(header.as_bytes());
    input.extend_from_slice(account);
    input.extend_from_slice(service);
    input.extend_from_slice(value);
    input
}

/// The credential those bytes are, or `None` when they are no credential.
fn credential_from(bytes: &[u8]) -> Option<Result<Credential, ()>> {
    if bytes.is_empty() {
        return None;
    }
    Some(
        std::str::from_utf8(bytes)
            .map_err(|_| ())
            .and_then(|text| Credential::new(text).map_err(|_| ())),
    )
}

/// Overwrites bytes a secret passed through.
fn scrub(bytes: &mut [u8]) {
    bytes.fill(0);
}

/// Whether a haystack holds a needle, over bytes that may not be text.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return needle.is_empty();
    }
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// How a process ended, in one word, for a trace line.
fn status_name(status: ExitStatus) -> String {
    match status {
        ExitStatus::Code(code) => format!("exited={code}"),
        ExitStatus::Signal(signal) => format!("signal={signal}"),
    }
}

#[cfg(test)]
mod tests;
