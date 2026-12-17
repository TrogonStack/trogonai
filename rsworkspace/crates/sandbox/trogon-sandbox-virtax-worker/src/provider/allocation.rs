use std::fs::File;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use trogon_sandbox_contract::LeaseAttemptIdentity;

use crate::provider::Provider;
use crate::provider_error::ProviderError;

#[derive(Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub(super) enum Allocation {
    CreatingDisk,
    Absent,
    Disk {
        disk: String,
    },
    CreatingMachine {
        disk: String,
    },
    Machine {
        disk: String,
        machine: String,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        working_dir: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    identity: LeaseAttemptIdentity,
    api: String,
    allocation: Allocation,
}

impl Provider {
    fn path(&self, identity: &LeaseAttemptIdentity) -> PathBuf {
        let attempt = Sha256::digest(identity.target.attempt_id.as_str().as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        self.config.state_dir.join(format!("allocation-{attempt}.json"))
    }

    pub(super) fn record(&self, identity: &LeaseAttemptIdentity, allocation: Allocation) -> Result<(), ProviderError> {
        let receipt = Receipt {
            identity: identity.clone(),
            api: self.config.api.clone(),
            allocation,
        };
        let file = NamedTempFile::new_in(&self.config.state_dir)?;
        serde_json::to_writer(file.as_file(), &receipt)?;
        file.as_file().sync_all()?;
        file.persist(self.path(identity)).map_err(|err| err.error)?;
        File::open(&self.config.state_dir)?.sync_all()?;
        Ok(())
    }

    pub(super) fn allocation(&self, identity: &LeaseAttemptIdentity) -> Result<Allocation, ProviderError> {
        let receipt: Receipt = serde_json::from_reader(File::open(self.path(identity))?)?;
        if receipt.identity != *identity || receipt.api != self.config.api {
            return Err(ProviderError::AssignmentMismatch);
        }
        Ok(receipt.allocation)
    }

    pub(super) fn forget(&self, identity: &LeaseAttemptIdentity) {
        if let Err(error) = std::fs::remove_file(self.path(identity))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "could not remove Virtax allocation evidence");
        }
    }
}
