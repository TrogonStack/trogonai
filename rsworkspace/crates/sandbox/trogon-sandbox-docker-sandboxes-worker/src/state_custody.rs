use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::Path;

use crate::ProviderError;

pub(crate) fn bind(state_dir: &Path, fingerprint: &str) -> Result<(), ProviderError> {
    let marker = state_dir.join("docker-account");
    match fs::read_to_string(&marker) {
        Ok(stored) => check_owner(&stored, fingerprint)?,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if state_dir.join("dispatch.db").try_exists()? {
                return Err(ProviderError::CustodyMismatch);
            }
            let mut pending = tempfile::NamedTempFile::new_in(state_dir)?;
            pending.write_all(fingerprint.as_bytes())?;
            pending.as_file().sync_all()?;
            match pending.persist_noclobber(&marker) {
                Ok(_) => {}
                Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
                    check_owner(&fs::read_to_string(&marker)?, fingerprint)?;
                }
                Err(error) => return Err(error.error.into()),
            }
        }
        Err(error) => return Err(error.into()),
    }
    File::open(state_dir)?.sync_all()?;
    Ok(())
}

fn check_owner(stored: &str, expected: &str) -> Result<(), ProviderError> {
    if stored == expected {
        Ok(())
    } else {
        Err(ProviderError::CustodyMismatch)
    }
}

#[cfg(test)]
mod tests;
