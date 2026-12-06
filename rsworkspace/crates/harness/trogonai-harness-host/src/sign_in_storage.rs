//! Where a sign-in session may be kept, and how the host answers for it.

use crate::env::Environment;
use crate::secrets::{SecretError, SecretStorePresence};
use crate::{OperatingSystem, Target};

mod constants;
pub use constants::{KEYCHAIN_DISABLE_VARIABLE, MAX_OAUTH_SESSION_BYTES, OAUTH_SESSION_SERVICE_NAME};

/// Where a native sign-in session is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInStorageBackend {
    /// The session lives in the profile directory as a private file.
    ProfileFile,
    /// The session lives in the macOS keychain under
    /// [`OAUTH_SESSION_SERVICE_NAME`].
    MacOsKeychain,
}

/// Why sign-in storage cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SignInStorageUnavailableError {
    /// The selected backend has no usable destination.
    #[error("credential storage is unavailable")]
    Unavailable,
}

/// Whether the macOS keychain has been turned off for this process.
///
/// Mirrors `native_keychain.isDisabled`.
#[must_use]
pub fn keychain_disabled(env: &dyn Environment) -> bool {
    match env.var(KEYCHAIN_DISABLE_VARIABLE).as_deref() {
        Some("1") => true,
        Some(value) => value.eq_ignore_ascii_case("true"),
        None => false,
    }
}

/// Picks the backend for an operating system and keychain setting.
///
/// Mirrors `selectStorageBackend`.
#[must_use]
pub const fn select_sign_in_storage_backend(os: OperatingSystem, keychain_disabled: bool) -> SignInStorageBackend {
    if matches!(os, OperatingSystem::MacOs) && !keychain_disabled {
        SignInStorageBackend::MacOsKeychain
    } else {
        SignInStorageBackend::ProfileFile
    }
}

/// The backend this build would use in production.
///
/// Mirrors `storageBackend`.
#[must_use]
pub fn sign_in_storage_backend(env: &dyn Environment) -> SignInStorageBackend {
    if cfg!(test) {
        return SignInStorageBackend::ProfileFile;
    }
    select_sign_in_storage_backend(Target::current().operating_system(), keychain_disabled(env))
}

/// Merges profile-file presence with keychain presence for sign-in status.
///
/// Mirrors `oauth_session.presence`.
#[must_use]
pub fn combine_sign_in_presence(
    file_presence: SecretStorePresence,
    backend: SignInStorageBackend,
    keychain_presence: Result<SecretStorePresence, SecretError>,
) -> SecretStorePresence {
    if backend == SignInStorageBackend::ProfileFile || file_presence == SecretStorePresence::Present {
        return file_presence;
    }
    let keychain_presence = match keychain_presence {
        Ok(presence) => presence,
        Err(_) => return SecretStorePresence::Unavailable,
    };
    if keychain_presence == SecretStorePresence::Present {
        return SecretStorePresence::Present;
    }
    if file_presence == SecretStorePresence::Missing && keychain_presence == SecretStorePresence::Missing {
        return SecretStorePresence::Missing;
    }
    SecretStorePresence::Unavailable
}

/// Whether sign-in may proceed when the profile file is not yet present.
///
/// Mirrors `requireSignInDestination`.
pub fn sign_in_destination_available(
    backend: SignInStorageBackend,
    profile_file_exists: bool,
    keychain_presence: Result<SecretStorePresence, SecretError>,
) -> Result<(), SignInStorageUnavailableError> {
    if backend == SignInStorageBackend::ProfileFile || profile_file_exists {
        return Ok(());
    }
    match keychain_presence {
        Ok(SecretStorePresence::Unavailable) | Err(_) => Err(SignInStorageUnavailableError::Unavailable),
        Ok(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests;
