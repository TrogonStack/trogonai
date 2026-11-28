//! Where a sign-in session may be kept, and how the host answers for it.

use crate::env::Environment;
use crate::secrets::{SecretError, SecretStorePresence};
use crate::{OperatingSystem, Target};

/// The generic-password service name for a stored OAuth session.
///
/// Mirrors `native_keychain.oauth_session_service_name`.
pub const OAUTH_SESSION_SERVICE_NAME: &str = "TROGONAI_OAUTH_SESSION_V1";

/// The largest session record the keychain path accepts.
///
/// Mirrors `native_keychain.max_oauth_session_bytes`.
pub const MAX_OAUTH_SESSION_BYTES: usize = 64 * 1024;

/// When set to `1` or `true`, macOS keychain storage is not selected.
///
/// Mirrors `native_keychain.isDisabled`.
pub const KEYCHAIN_DISABLE_VARIABLE: &str = "TROGONAI_AGENT_DISABLE_KEYCHAIN";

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
pub enum SignInStorageUnavailable {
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
) -> Result<(), SignInStorageUnavailable> {
    if backend == SignInStorageBackend::ProfileFile || profile_file_exists {
        return Ok(());
    }
    match keychain_presence {
        Ok(SecretStorePresence::Unavailable) | Err(_) => Err(SignInStorageUnavailable::Unavailable),
        Ok(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::MapEnvironment;

    #[test]
    fn macos_with_keychain_enabled_prefers_the_keychain() {
        assert_eq!(
            select_sign_in_storage_backend(OperatingSystem::MacOs, false),
            SignInStorageBackend::MacOsKeychain
        );
    }

    #[test]
    fn macos_with_keychain_disabled_uses_the_profile_file() {
        assert_eq!(
            select_sign_in_storage_backend(OperatingSystem::MacOs, true),
            SignInStorageBackend::ProfileFile
        );
    }

    #[test]
    fn non_macos_platforms_always_use_the_profile_file() {
        for os in [
            OperatingSystem::Linux,
            OperatingSystem::Windows,
            OperatingSystem::Wasi,
            OperatingSystem::Other,
        ] {
            assert_eq!(
                select_sign_in_storage_backend(os, false),
                SignInStorageBackend::ProfileFile
            );
        }
    }

    #[test]
    fn the_disable_variable_is_recognized_in_either_spelling() {
        let disabled = MapEnvironment::new().with(KEYCHAIN_DISABLE_VARIABLE, "1");
        assert!(keychain_disabled(&disabled));

        let disabled = MapEnvironment::new().with(KEYCHAIN_DISABLE_VARIABLE, "TRUE");
        assert!(keychain_disabled(&disabled));

        let enabled = MapEnvironment::new().with(KEYCHAIN_DISABLE_VARIABLE, "0");
        assert!(!keychain_disabled(&enabled));
    }

    #[test]
    fn under_test_the_backend_is_always_the_profile_file() {
        let env = MapEnvironment::new();
        assert_eq!(sign_in_storage_backend(&env), SignInStorageBackend::ProfileFile);
    }

    #[test]
    fn profile_file_presence_wins_when_the_backend_is_the_profile_file() {
        assert_eq!(
            combine_sign_in_presence(
                SecretStorePresence::Missing,
                SignInStorageBackend::ProfileFile,
                Ok(SecretStorePresence::Present),
            ),
            SecretStorePresence::Missing
        );
    }

    #[test]
    fn a_present_profile_file_is_reported_even_when_keychain_is_selected() {
        assert_eq!(
            combine_sign_in_presence(
                SecretStorePresence::Present,
                SignInStorageBackend::MacOsKeychain,
                Ok(SecretStorePresence::Missing),
            ),
            SecretStorePresence::Present
        );
    }

    #[test]
    fn keychain_presence_is_consulted_when_the_file_is_not_present() {
        assert_eq!(
            combine_sign_in_presence(
                SecretStorePresence::Missing,
                SignInStorageBackend::MacOsKeychain,
                Ok(SecretStorePresence::Present),
            ),
            SecretStorePresence::Present
        );
    }

    #[test]
    fn both_missing_means_missing() {
        assert_eq!(
            combine_sign_in_presence(
                SecretStorePresence::Missing,
                SignInStorageBackend::MacOsKeychain,
                Ok(SecretStorePresence::Missing),
            ),
            SecretStorePresence::Missing
        );
    }

    #[test]
    fn a_keychain_fault_becomes_unavailable() {
        assert_eq!(
            combine_sign_in_presence(
                SecretStorePresence::Missing,
                SignInStorageBackend::MacOsKeychain,
                Err(SecretError::Unreadable),
            ),
            SecretStorePresence::Unavailable
        );
    }

    #[test]
    fn sign_in_may_use_keychain_when_the_profile_file_does_not_exist_yet() {
        assert!(
            sign_in_destination_available(
                SignInStorageBackend::MacOsKeychain,
                false,
                Ok(SecretStorePresence::Missing),
            )
            .is_ok()
        );
    }

    #[test]
    fn sign_in_is_refused_when_keychain_is_unavailable_and_no_file_exists() {
        assert_eq!(
            sign_in_destination_available(
                SignInStorageBackend::MacOsKeychain,
                false,
                Ok(SecretStorePresence::Unavailable),
            ),
            Err(SignInStorageUnavailable::Unavailable)
        );
    }
}
