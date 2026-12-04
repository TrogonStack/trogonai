//! Whether credential files exist and may be written in the profile directory.

use trogonai_harness_host::private_state::{
    FileKind, HostFailureError, LeafName, Mode, PrivateDirHandle, PrivateStore, Stat,
};
use trogonai_harness_host::{SecretStorePresence, Tracer, trace_log};

use crate::session_store::StoreError;

mod constants;
use constants::TRACE_SCOPE;

/// Why a credential storage operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StorageOperationError {
    /// The host ran out of memory.
    #[error("out of memory")]
    OutOfMemory,
    /// The operation was cancelled.
    #[error("cancelled")]
    Cancelled,
    /// Another process holds the session lock.
    #[error("session lock is busy")]
    LockBusy,
    /// Storage could not be used for a reason other than the three above.
    #[error("credential storage is unavailable")]
    Unavailable,
}

impl StorageOperationError {
    /// The short name a trace line records.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::OutOfMemory => "OutOfMemory",
            Self::Cancelled => "Cancelled",
            Self::LockBusy => "LockBusy",
            Self::Unavailable => "CredentialStorageUnavailable",
        }
    }
}

/// Whether a credential file is present in the profile directory.
///
/// On WebAssembly builds this always answers [`SecretStorePresence::Missing`],
/// because native profile files are not consulted there.
pub async fn profile_file(home: &PrivateStore, auth_file: &LeafName, max_bytes: u64) -> SecretStorePresence {
    if cfg!(target_family = "wasm") {
        return SecretStorePresence::Missing;
    }

    let profile = home.profile_directory();
    let profile_dir = match home.handle().open_child_dir(&profile).await {
        Ok(Some(profile_dir)) => profile_dir,
        Ok(None) => return SecretStorePresence::Missing,
        Err(_) => return SecretStorePresence::Unavailable,
    };

    profile_file_in_dir(profile_dir.as_ref(), auth_file, max_bytes).await
}

/// Returns whether the credential file exists after checking both write targets.
///
/// On WebAssembly builds this answers `Ok(false)` without touching storage.
pub async fn require_writable_profile_file(
    home: &PrivateStore,
    auth_file: &LeafName,
    lock_file: &LeafName,
) -> Result<bool, StorageOperationError> {
    if cfg!(target_family = "wasm") {
        return Ok(false);
    }

    let profile = home.profile_directory();
    let profile_dir = match home.handle().open_child_dir(&profile).await {
        Ok(Some(profile_dir)) => profile_dir,
        Ok(None) => {
            let home_stat = home.handle().stat().await.map_err(map_host_failure)?;
            if !home_stat.mode.is_writable() {
                return Err(StorageOperationError::Unavailable);
            }
            return Ok(false);
        }
        Err(failure) => return Err(map_host_failure(failure)),
    };

    let exists = require_writable_in_dir(profile_dir.as_ref(), auth_file).await?;
    require_writable_in_dir(profile_dir.as_ref(), lock_file).await?;
    Ok(exists)
}

/// Storage-origin errors must not be interpreted as OAuth `AccessDenied`.
pub fn storage_error(tracer: Tracer, file_name: &str, error: impl StorageErrorSource) -> StorageOperationError {
    let mapped = error.into_storage_operation_error();
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "credential storage operation failed file={file_name} err={}",
        mapped.name()
    );
    mapped
}

/// Something a storage path may fail with.
pub trait StorageErrorSource {
    /// Maps the failure to the storage-specific error vocabulary.
    fn into_storage_operation_error(self) -> StorageOperationError;
}

impl StorageErrorSource for StorageOperationError {
    fn into_storage_operation_error(self) -> StorageOperationError {
        self
    }
}

impl StorageErrorSource for StoreError {
    fn into_storage_operation_error(self) -> StorageOperationError {
        match self {
            Self::Locked(_) => StorageOperationError::LockBusy,
            _ => StorageOperationError::Unavailable,
        }
    }
}

impl StorageErrorSource for HostFailureError {
    fn into_storage_operation_error(self) -> StorageOperationError {
        map_host_failure(self)
    }
}

/// Borrows the verified store directory and checks metadata without changing it.
pub async fn require_writable_in_dir(
    dir: &dyn PrivateDirHandle,
    file_name: &LeafName,
) -> Result<bool, StorageOperationError> {
    let dir_stat = dir.stat().await.map_err(map_host_failure)?;
    if !dir_stat.mode.is_writable() {
        return Err(StorageOperationError::Unavailable);
    }

    let Some(stat) = dir.stat_child(file_name).await.map_err(map_host_failure)? else {
        return Ok(false);
    };

    if !matches!(stat.kind, FileKind::File) || stat.links != 1 || stat.mode.bits() != Mode::PRIVATE_FILE.bits() {
        return Err(StorageOperationError::Unavailable);
    }
    Ok(true)
}

async fn profile_file_in_dir(
    profile: &dyn PrivateDirHandle,
    file_name: &LeafName,
    max_bytes: u64,
) -> SecretStorePresence {
    let stat = match profile.stat_child(file_name).await {
        Ok(Some(stat)) => stat,
        Ok(None) => return SecretStorePresence::Missing,
        Err(_) => return SecretStorePresence::Unavailable,
    };

    if !readable_only_by_its_owner(stat) || stat.size == 0 || stat.size > max_bytes {
        return SecretStorePresence::Unavailable;
    }
    SecretStorePresence::Present
}

fn readable_only_by_its_owner(stat: Stat) -> bool {
    matches!(stat.kind, FileKind::File) && stat.mode.bits() & 0o077 == 0
}

fn map_host_failure(_failure: HostFailureError) -> StorageOperationError {
    StorageOperationError::Unavailable
}

#[cfg(test)]
mod tests;
