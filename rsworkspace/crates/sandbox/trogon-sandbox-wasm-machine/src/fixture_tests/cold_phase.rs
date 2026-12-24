use std::error::Error;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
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
mod tests;
