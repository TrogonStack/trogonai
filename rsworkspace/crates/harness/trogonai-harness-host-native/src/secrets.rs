//! The credential trogonai keeps for one person, in a file only they can read.
//!
//! Here each backend is a value implementing [`trogonai_harness_host::SecretStore`] and which one a binary installs is a line in the binary, so neither has to be compiled to decide the other is not wanted.
//!
//! What this half is for is the mode. A credential in a file is private only
//! while nothing else can read the file, so the write creates it `0600` and
//! confirms `0600` afterwards, and the read refuses a file anybody else can
//! reach rather than handing back what it found.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::private_state::{
    FileKind, HostFailureError, LeafName, PrivateDirHandle, PrivateStore, Stat,
};
use trogonai_harness_host::{Environment, SecretError, SecretStore, SecretStorePresence, Tracer, trace_log};
#[cfg(test)]
use trogonai_harness_types::Profile;

mod constants;
pub use constants::{BACKEND_LABEL, DISABLE_VARIABLE};
use constants::{INSECURE, MAX_KEY_FILE_BYTES, TRACE_SCOPE};

/// Credentials kept as files in the profile directory.
///
/// One name, one file: `load("api-key")` reads `~/.trogonai-agent/api-key`.
pub struct ProfileSecretStore {
    home: PrivateStore,
    profile: LeafName,
    env: Arc<dyn Environment>,
    tracer: Tracer,
}

impl ProfileSecretStore {
    /// The store in the profile directory of an already-open home directory.
    ///
    /// Resolving `HOME` and opening it are not steps of a load here, because a
    /// store cannot be built without the open directory. Whoever assembles the
    /// host does that once and reports it once, rather than every read and write
    /// answering for it again.
    #[must_use]
    pub fn new(home: PrivateStore, env: Arc<dyn Environment>, tracer: Tracer) -> Self {
        Self {
            profile: home.profile_directory(),
            home,
            env,
            tracer,
        }
    }

    /// Selects a profile beneath the already-open parent directory.
    #[must_use]
    pub fn with_profile_directory(mut self, profile: LeafName) -> Self {
        self.profile = profile;
        self
    }

    /// The profile directory, if the person has one, creating nothing.
    async fn existing_profile(&self) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        self.home.handle().open_child_dir(&self.profile).await
    }

    /// The name of the file a credential is kept in.
    fn file_name(&self, key: &str) -> Option<LeafName> {
        LeafName::new(key).ok()
    }

    fn load_failed(&self, step: &str, error: &str) -> SecretError {
        trace_log!(self.tracer, TRACE_SCOPE, "load failed step={step} err={error}");
        match error {
            INSECURE => SecretError::Insecure,
            _ => SecretError::Unreadable,
        }
    }

    fn write_failed(&self, step: &str, error: &str) -> SecretError {
        trace_log!(self.tracer, TRACE_SCOPE, "store failed step={step} err={error}");
        SecretError::WriteFailed(format!("step={step} err={error}"))
    }
}

impl std::fmt::Debug for ProfileSecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProfileSecretStore")
            .field("profile", &self.profile)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl SecretStore for ProfileSecretStore {
    fn backend_label(&self) -> &str {
        BACKEND_LABEL
    }

    fn is_disabled(&self) -> bool {
        self.env
            .var(DISABLE_VARIABLE)
            .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
    }

    /// Answers from the key file's metadata alone: the file is never opened for reading, so a
    /// presence check never puts a secret's bytes in memory.
    async fn presence(&self, key: &str) -> SecretStorePresence {
        if self.is_disabled() {
            return SecretStorePresence::Missing;
        }
        let Some(name) = self.file_name(key) else {
            return SecretStorePresence::Unavailable;
        };
        let profile = match self.existing_profile().await {
            Ok(Some(profile)) => profile,
            Ok(None) => return SecretStorePresence::Missing,
            Err(_) => return SecretStorePresence::Unavailable,
        };
        match profile.stat_child(&name).await {
            Ok(Some(stat)) if readable_only_by_its_owner(stat) => {
                if stat.size == 0 {
                    SecretStorePresence::Missing
                } else {
                    SecretStorePresence::Present
                }
            }
            Ok(Some(_)) => SecretStorePresence::Unavailable,
            Ok(None) => SecretStorePresence::Missing,
            Err(_) => SecretStorePresence::Unavailable,
        }
    }

    async fn load(&self, key: &str) -> Result<Option<String>, SecretError> {
        let Some(name) = self.file_name(key) else {
            return Err(self.load_failed("key", "UnsafeName"));
        };
        let Some(profile) = self
            .existing_profile()
            .await
            .map_err(|failure| self.load_failed("open_profile", failure.name()))?
        else {
            return Ok(None);
        };
        let Some(file) = profile
            .open_child_file(&name)
            .await
            .map_err(|failure| self.load_failed("open_file", failure.name()))?
        else {
            return Ok(None);
        };

        let stat = file
            .stat()
            .await
            .map_err(|failure| self.load_failed("stat", failure.name()))?;
        if !readable_only_by_its_owner(stat) {
            return Err(self.load_failed("permissions", INSECURE));
        }

        let bytes = file
            .read_all(MAX_KEY_FILE_BYTES)
            .await
            .map_err(|failure| self.load_failed("read", failure.name()))?;
        let trimmed = trim_line_endings(&bytes);
        if trimmed.is_empty() {
            return Ok(None);
        }
        std::str::from_utf8(trimmed)
            .map(|value| Some(value.to_owned()))
            .map_err(|_| self.load_failed("decode", "InvalidUtf8"))
    }

    async fn store(&self, key: &str, value: &str) -> Result<(), SecretError> {
        // Refused before anything is opened, and without a trace line: no step
        // failed, and what this scope records is which step failed.
        if value.is_empty() {
            return Err(SecretError::WriteFailed(
                "an empty value is not a credential".to_owned(),
            ));
        }
        let Some(name) = self.file_name(key) else {
            return Err(self.write_failed("key", "UnsafeName"));
        };
        let profile = self
            .home
            .child(&self.profile)
            .await
            .map_err(|error| self.write_failed("open_profile", error.name()))?;
        profile
            .replace(&name, value.as_bytes())
            .await
            .map_err(|error| self.write_failed("replace", error.name()))
    }

    async fn delete(&self, key: &str) -> Result<(), SecretError> {
        let Some(name) = self.file_name(key) else {
            return Err(self.write_failed("key", "UnsafeName"));
        };
        let Some(profile) = self
            .existing_profile()
            .await
            .map_err(|failure| self.write_failed("open_profile", failure.name()))?
        else {
            return Ok(());
        };
        match profile.remove_child(&name).await {
            Ok(()) | Err(HostFailureError::NotFound) => Ok(()),
            Err(failure) => Err(self.write_failed("remove", failure.name())),
        }
    }
}

/// Whether a stored credential is out of everyone else's reach.
///
/// `loadFromDir`'s own check, and weaker than [`Stat::is_private_file`] on
/// purpose. It accepts any mode that grants nothing to group or other, so a key
/// file whose owner has taken their own write access away at `0400` still loads,
/// and it counts no links, because a second name for a file only its owner can
/// read is a second name only its owner can read. The write side is the strict
/// one: it is what decides the mode, so it can insist on exactly `0600`.
const fn readable_only_by_its_owner(stat: Stat) -> bool {
    matches!(stat.kind, FileKind::File) && stat.mode.bits() & 0o077 == 0
}

/// The key without the line endings a text editor leaves around it.
///
/// Both ends, as `std.mem.trim` does: a key file is something a person may have
/// written by hand, and a newline they could not see is not part of their key.
pub(crate) fn trim_line_endings(bytes: &[u8]) -> &[u8] {
    let ending = |byte: &u8| matches!(*byte, b'\r' | b'\n');
    let start = bytes.iter().position(|byte| !ending(byte));
    match start {
        None => &[],
        Some(start) => {
            let end = bytes
                .iter()
                .rposition(|byte| !ending(byte))
                .map_or(start, |last| last + 1);
            &bytes[start..end]
        }
    }
}

#[cfg(test)]
mod tests;
