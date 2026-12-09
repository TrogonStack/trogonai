use std::error::Error;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::Path;

use serde::Serialize;
use trogon_std::env::{ReadEnv as _, SystemEnv};

const MAX_RECORDS: u8 = 16;
const MAX_RECORD_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ColdPhase {
    Setup,
    ColdBoot,
    FirstShell,
    FileChecksum,
    Capture,
    Restore,
    RestoreChecksum,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum PhaseState {
    Started,
    Passed,
    Failed,
}

#[derive(Serialize)]
struct Record {
    schema: &'static str,
    pid: u32,
    sequence: u8,
    phase: ColdPhase,
    state: PhaseState,
}

#[derive(Debug, thiserror::Error)]
enum JournalError {
    #[error("cold phase evidence I/O failed")]
    Io(#[from] std::io::Error),
    #[error("cold phase evidence serialization failed")]
    Serialization(#[from] serde_json::Error),
    #[error("cold phase evidence budget exceeded")]
    Budget,
    #[error("cold phase evidence destination is not a new regular file")]
    Destination,
}

#[derive(Debug, thiserror::Error)]
#[error("cold operation and phase evidence both failed")]
struct CompletionError {
    #[source]
    operation: Box<dyn Error>,
    journal: JournalError,
}

pub(super) struct ColdPhaseJournal {
    file: Option<File>,
    sequence: u8,
}

impl ColdPhaseJournal {
    pub(super) fn from_environment() -> Result<Self, Box<dyn Error>> {
        match SystemEnv.var_os("SANDBOX_COLD_PHASE_PATH") {
            Some(path) => Ok(Self::open(Path::new(&path))?),
            None => Ok(Self::disabled()),
        }
    }

    fn disabled() -> Self {
        Self {
            file: None,
            sequence: 0,
        }
    }

    fn open(path: &Path) -> Result<Self, JournalError> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
            options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        }
        let file = options.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() != 0 {
            return Err(JournalError::Destination);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if metadata.nlink() != 1 {
                return Err(JournalError::Destination);
            }
        }
        Ok(Self {
            file: Some(file),
            sequence: 0,
        })
    }

    fn record(&mut self, phase: ColdPhase, state: PhaseState) -> Result<(), JournalError> {
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        if self.sequence >= MAX_RECORDS {
            return Err(JournalError::Budget);
        }
        let next = self.sequence + 1;
        let bytes = serde_json::to_vec(&Record {
            schema: "standalone-cold-phase-v1",
            pid: std::process::id(),
            sequence: next,
            phase,
            state,
        })?;
        if bytes.len() + 1 > MAX_RECORD_BYTES {
            return Err(JournalError::Budget);
        }
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.flush()?;
        self.sequence = next;
        Ok(())
    }

    pub(super) fn run<T>(
        &mut self,
        phase: ColdPhase,
        action: impl FnOnce() -> Result<T, Box<dyn Error>>,
    ) -> Result<T, Box<dyn Error>> {
        if self.file.is_some() && self.sequence > MAX_RECORDS - 2 {
            return Err(JournalError::Budget.into());
        }
        self.record(phase, PhaseState::Started)?;
        match action() {
            Ok(value) => {
                self.record(phase, PhaseState::Passed)?;
                Ok(value)
            }
            Err(operation) => match self.record(phase, PhaseState::Failed) {
                Ok(()) => Err(operation),
                Err(journal) => Err(CompletionError { operation, journal }.into()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ColdPhase, ColdPhaseJournal, JournalError};
    use std::error::Error;
    use std::io::ErrorKind;

    type TestResult = Result<(), Box<dyn Error>>;

    #[test]
    fn cold_phase_records_success_and_failure_without_payload_or_error_text() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("phase.jsonl");
        let mut journal = ColdPhaseJournal::open(&path)?;
        assert_eq!(journal.run(ColdPhase::FirstShell, || Ok(7))?, 7);
        let result: Result<(), Box<dyn Error>> = journal.run(ColdPhase::FileChecksum, || {
            Err(std::io::Error::new(ErrorKind::PermissionDenied, "private synthetic diagnostic").into())
        });
        assert_eq!(
            result
                .err()
                .and_then(|error| error.downcast::<std::io::Error>().ok())
                .map(|error| error.kind()),
            Some(ErrorKind::PermissionDenied)
        );
        journal.run(ColdPhase::Restore, || Ok(()))?;
        drop(journal);
        let bytes = std::fs::read(&path)?;
        assert!(!String::from_utf8_lossy(&bytes).contains("private synthetic diagnostic"));
        let records = bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(serde_json::from_slice::<serde_json::Value>)
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(records.len(), 6);
        assert_eq!(
            records
                .iter()
                .map(|record| (record["phase"].as_str(), record["state"].as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some("first_shell"), Some("started")),
                (Some("first_shell"), Some("passed")),
                (Some("file_checksum"), Some("started")),
                (Some("file_checksum"), Some("failed")),
                (Some("restore"), Some("started")),
                (Some("restore"), Some("passed"))
            ]
        );
        for (index, record) in records.iter().enumerate() {
            assert_eq!(record["sequence"].as_u64(), Some(index as u64 + 1));
            assert_eq!(record.as_object().map(|object| object.len()), Some(5));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
        }
        Ok(())
    }

    #[test]
    fn cold_phase_budget_refuses_before_the_next_operation() -> TestResult {
        let dir = tempfile::tempdir()?;
        let mut journal = ColdPhaseJournal::open(&dir.path().join("phase.jsonl"))?;
        for _ in 0..8 {
            journal.run(ColdPhase::FirstShell, || Ok(()))?;
        }
        let mut called = false;
        let result = journal.run(ColdPhase::Restore, || {
            called = true;
            Ok(())
        });
        assert!(!called);
        assert!(
            result
                .err()
                .is_some_and(|error| matches!(error.downcast_ref::<JournalError>(), Some(JournalError::Budget)))
        );
        Ok(())
    }

    #[test]
    fn cold_phase_existing_destination_is_never_overwritten() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("phase.jsonl");
        std::fs::write(&path, b"preserve")?;
        assert!(ColdPhaseJournal::open(&path).is_err());
        assert_eq!(std::fs::read(&path)?, b"preserve");
        Ok(())
    }

    #[test]
    fn cold_phase_disabled_writer_keeps_operation_results_and_has_no_file() -> TestResult {
        let mut journal = ColdPhaseJournal::disabled();
        for _ in 0..32 {
            assert_eq!(journal.run(ColdPhase::FirstShell, || Ok(9))?, 9);
        }
        assert!(journal.file.is_none());
        assert_eq!(journal.sequence, 0);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn cold_phase_symlink_is_refused_without_touching_target() -> TestResult {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("target");
        let link = dir.path().join("phase.jsonl");
        std::fs::write(&target, b"preserve")?;
        std::os::unix::fs::symlink(&target, &link)?;
        assert!(ColdPhaseJournal::open(&link).is_err());
        assert_eq!(std::fs::read(target)?, b"preserve");
        Ok(())
    }
}
