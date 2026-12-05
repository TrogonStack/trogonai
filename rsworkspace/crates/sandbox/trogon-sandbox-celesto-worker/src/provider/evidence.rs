use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::LeaseAttemptIdentity;

const VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub(crate) enum EvidenceError {
    #[error("Celesto evidence store I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("Celesto evidence store is unreadable: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Celesto evidence store format is unsupported")]
    Version,
    #[error("Celesto evidence record belongs to another attempt")]
    IdentityMismatch,
    #[error("Celesto create was already recorded for this attempt")]
    CreateAlreadyRecorded,
    #[error("Celesto evidence record is missing")]
    Missing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CreateState {
    Started,
    Accepted,
    Unconfirmed,
    Refused,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct CreateEvidence {
    pub(super) idempotency_key: String,
    pub(super) request: serde_json::Value,
    pub(super) account_fingerprint: String,
    pub(super) state: CreateState,
    pub(super) computer_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DeleteEvidence {
    computer_id: String,
    account_fingerprint: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AttemptEvidence {
    version: u32,
    identity: LeaseAttemptIdentity,
    #[serde(default)]
    create: Option<CreateEvidence>,
    #[serde(default)]
    delete_accepted: Option<DeleteEvidence>,
}

pub(super) struct EvidenceStore {
    directory: PathBuf,
    records: HashMap<String, AttemptEvidence>,
}

impl EvidenceStore {
    pub(super) fn open(directory: PathBuf) -> Result<Self, EvidenceError> {
        if !directory.exists() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&directory)?;
            }
            #[cfg(not(unix))]
            std::fs::create_dir_all(&directory)?;
        }
        let mut records = HashMap::new();
        for entry in std::fs::read_dir(&directory)? {
            let path = entry?.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            let record: AttemptEvidence = serde_json::from_slice(&std::fs::read(&path)?)?;
            if record.version != VERSION {
                return Err(EvidenceError::Version);
            }
            let attempt = record.identity.target.attempt_id.as_str();
            if path.file_stem().and_then(|stem| stem.to_str()) != Some(attempt) {
                return Err(EvidenceError::IdentityMismatch);
            }
            records.insert(attempt.to_owned(), record);
        }
        Ok(Self { directory, records })
    }

    pub(super) fn begin_create(
        &mut self,
        identity: &LeaseAttemptIdentity,
        idempotency_key: String,
        request: serde_json::Value,
        account_fingerprint: &str,
    ) -> Result<(), EvidenceError> {
        let attempt = identity.target.attempt_id.as_str();
        let mut record = self.records.get(attempt).cloned().unwrap_or_else(|| AttemptEvidence {
            version: VERSION,
            identity: identity.clone(),
            create: None,
            delete_accepted: None,
        });
        if &record.identity != identity {
            return Err(EvidenceError::IdentityMismatch);
        }
        if record.create.is_some() {
            return Err(EvidenceError::CreateAlreadyRecorded);
        }
        let create = CreateEvidence {
            idempotency_key,
            request,
            account_fingerprint: account_fingerprint.to_owned(),
            state: CreateState::Started,
            computer_id: None,
        };
        record.create = Some(create);
        self.persist(&record)?;
        self.records.insert(attempt.to_owned(), record);
        Ok(())
    }

    pub(super) fn create_accepted(
        &mut self,
        identity: &LeaseAttemptIdentity,
        computer: &str,
    ) -> Result<(), EvidenceError> {
        self.update_create(identity, |create| {
            create.state = CreateState::Accepted;
            create.computer_id = Some(computer.to_owned());
        })
    }

    pub(super) fn create_unconfirmed(&mut self, identity: &LeaseAttemptIdentity) -> Result<(), EvidenceError> {
        self.update_create(identity, |create| create.state = CreateState::Unconfirmed)
    }

    pub(super) fn create_refused(&mut self, identity: &LeaseAttemptIdentity) -> Result<(), EvidenceError> {
        self.update_create(identity, |create| create.state = CreateState::Refused)
    }

    pub(super) fn accepted_computer(&self, identity: &LeaseAttemptIdentity) -> Result<Option<String>, EvidenceError> {
        let Some(record) = self.records.get(identity.target.attempt_id.as_str()) else {
            return Ok(None);
        };
        if &record.identity != identity {
            return Err(EvidenceError::IdentityMismatch);
        }
        Ok(record.create.as_ref().and_then(|create| {
            (create.state == CreateState::Accepted)
                .then(|| create.computer_id.clone())
                .flatten()
        }))
    }

    pub(super) fn unconfirmed_create(
        &self,
        identity: &LeaseAttemptIdentity,
    ) -> Result<Option<CreateEvidence>, EvidenceError> {
        let Some(record) = self.records.get(identity.target.attempt_id.as_str()) else {
            return Ok(None);
        };
        if &record.identity != identity {
            return Err(EvidenceError::IdentityMismatch);
        }
        Ok(record.create.as_ref().and_then(|create| {
            matches!(create.state, CreateState::Started | CreateState::Unconfirmed).then(|| create.clone())
        }))
    }

    pub(super) fn create_was_refused(&self, identity: &LeaseAttemptIdentity) -> Result<bool, EvidenceError> {
        let Some(record) = self.records.get(identity.target.attempt_id.as_str()) else {
            return Ok(false);
        };
        if &record.identity != identity {
            return Err(EvidenceError::IdentityMismatch);
        }
        Ok(record
            .create
            .as_ref()
            .is_some_and(|create| create.state == CreateState::Refused))
    }

    pub(super) fn record_delete_accepted(
        &mut self,
        identity: &LeaseAttemptIdentity,
        computer: &str,
        account_fingerprint: &str,
    ) -> Result<(), EvidenceError> {
        let attempt = identity.target.attempt_id.as_str();
        let mut record = self.records.get(attempt).cloned().unwrap_or_else(|| AttemptEvidence {
            version: VERSION,
            identity: identity.clone(),
            create: None,
            delete_accepted: None,
        });
        if &record.identity != identity {
            return Err(EvidenceError::IdentityMismatch);
        }
        record.delete_accepted = Some(DeleteEvidence {
            computer_id: computer.to_owned(),
            account_fingerprint: account_fingerprint.to_owned(),
        });
        self.persist(&record)?;
        self.records.insert(attempt.to_owned(), record);
        Ok(())
    }

    pub(super) fn delete_was_accepted(
        &self,
        identity: &LeaseAttemptIdentity,
        computer: &str,
        account_fingerprint: &str,
    ) -> bool {
        self.records
            .get(identity.target.attempt_id.as_str())
            .filter(|record| &record.identity == identity)
            .and_then(|record| record.delete_accepted.as_ref())
            .is_some_and(|delete| delete.computer_id == computer && delete.account_fingerprint == account_fingerprint)
    }

    pub(super) fn remove(&mut self, identity: &LeaseAttemptIdentity) -> Result<(), EvidenceError> {
        let attempt = identity.target.attempt_id.as_str();
        self.records.remove(attempt);
        match std::fs::remove_file(self.path(attempt)) {
            Ok(()) => {
                File::open(&self.directory)?.sync_all()?;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn update_create(
        &mut self,
        identity: &LeaseAttemptIdentity,
        update: impl FnOnce(&mut CreateEvidence),
    ) -> Result<(), EvidenceError> {
        let attempt = identity.target.attempt_id.as_str();
        let mut record = self.records.get(attempt).cloned().ok_or(EvidenceError::Missing)?;
        if &record.identity != identity {
            return Err(EvidenceError::IdentityMismatch);
        }
        let create = record.create.as_mut().ok_or(EvidenceError::Missing)?;
        update(create);
        self.persist(&record)?;
        self.records.insert(attempt.to_owned(), record);
        Ok(())
    }

    fn path(&self, attempt: &str) -> PathBuf {
        self.directory.join(format!("{attempt}.json"))
    }

    fn persist(&self, record: &AttemptEvidence) -> Result<(), EvidenceError> {
        let path = self.path(record.identity.target.attempt_id.as_str());
        let temporary = path.with_extension("tmp");
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(temporary)?;
        serde_json::to_writer(&mut file, record)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        std::fs::rename(path.with_extension("tmp"), &path)?;
        File::open(&self.directory)?.sync_all()?;
        Ok(())
    }
}

pub(super) fn request_json(request: &impl Serialize) -> Result<serde_json::Value, EvidenceError> {
    Ok(serde_json::to_value(request)?)
}
