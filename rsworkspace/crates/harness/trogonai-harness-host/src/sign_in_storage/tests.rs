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
        Err(SignInStorageUnavailableError::Unavailable)
    );
}
