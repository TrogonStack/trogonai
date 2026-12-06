use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Tracer;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::Profile;

use super::*;

#[test]
fn missing_native_profile_root_is_missing() {
    let home = PrivateStore::new(MemoryPrivateDir::new() as Arc<dyn PrivateDirHandle>);
    let auth_file = LeafName::new(Profile::AUTH_FILE).expect("one name");

    assert_eq!(
        block_on(profile_file(&home, &auth_file, 1024)),
        SecretStorePresence::Missing
    );
}

#[test]
fn credential_write_admission_accepts_missing_files_and_rejects_read_only_targets() {
    let home = PrivateStore::new(MemoryPrivateDir::new() as Arc<dyn PrivateDirHandle>);
    let profile_name = LeafName::new(Profile::DIR_NAME).expect("one name");
    let auth_file = LeafName::new("auth.json").expect("one name");
    let lock_file = LeafName::new("auth.lock").expect("one name");

    let profile = block_on(home.child(&profile_name)).expect("a writable profile");

    assert!(!block_on(require_writable_in_dir(profile.handle().as_ref(), &auth_file)).expect("a writable directory"));

    block_on(profile.replace(&auth_file, b"{}")).expect("a private auth file");

    assert!(block_on(require_writable_in_dir(profile.handle().as_ref(), &auth_file)).expect("a writable directory"));

    for mode in [Mode::new(0o400), Mode::new(0o200), Mode::new(0o700)] {
        let file = block_on(profile.handle().open_child_file(&auth_file))
            .expect("an open profile")
            .expect("the auth file is there");
        block_on(file.set_permissions(mode)).expect("permissions can be changed");
        assert_eq!(
            block_on(require_writable_in_dir(profile.handle().as_ref(), &auth_file)),
            Err(StorageOperationError::Unavailable)
        );
        block_on(file.set_permissions(Mode::PRIVATE_FILE)).expect("restore private file mode");
    }

    assert!(block_on(require_writable_profile_file(&home, &auth_file, &lock_file)).expect("both targets are writable"));
}

#[test]
fn storage_errors_are_classified_without_touching_oauth_vocabulary() {
    assert_eq!(
        storage_error(
            Tracer::disabled(),
            "auth.json",
            StoreError::Locked(trogonai_harness_host::private_state::LockError::Busy)
        ),
        StorageOperationError::LockBusy
    );
    assert_eq!(
        storage_error(Tracer::disabled(), "auth.json", HostFailureError::PermissionDenied),
        StorageOperationError::Unavailable
    );
}
