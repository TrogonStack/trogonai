use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;
use trogon_sandbox_wasm_machine::{ExceptionRetirementObservation, ExceptionRetirementStatus, Machine, MachineError};
use trogon_std::env::{ReadEnv as _, SystemEnv};

use super::TestResult;

const MAX_RECORDS: u8 = 120;
const MAX_RECORD_BYTES: usize = 1024;
const MIN_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Available,
    MissingExport,
    WrongSignature,
    UnsupportedVersion,
    NoMachine,
    InvalidIndex,
    Malformed,
    FuelError,
    FuelExhausted,
    ExecutionError,
}

#[derive(Clone, Copy)]
struct Sample {
    status: Status,
    words: Option<[i64; 22]>,
}

impl Sample {
    fn available(words: [i64; 22]) -> Self {
        Self {
            status: Status::Available,
            words: Some(words),
        }
    }

    fn failure(error: &MachineError) -> Self {
        let status = match error {
            MachineError::ExceptionRetirementFuel => Status::FuelError,
            MachineError::ExceptionRetirementOutOfFuel => Status::FuelExhausted,
            _ => Status::ExecutionError,
        };
        Self { status, words: None }
    }
}

impl From<ExceptionRetirementObservation> for Sample {
    fn from(observation: ExceptionRetirementObservation) -> Self {
        let status = match observation.status() {
            ExceptionRetirementStatus::Available => Status::Available,
            ExceptionRetirementStatus::MissingExport => Status::MissingExport,
            ExceptionRetirementStatus::WrongSignature => Status::WrongSignature,
            ExceptionRetirementStatus::UnsupportedVersion => Status::UnsupportedVersion,
            ExceptionRetirementStatus::NoMachine => Status::NoMachine,
            ExceptionRetirementStatus::InvalidIndex => Status::InvalidIndex,
            ExceptionRetirementStatus::Malformed => Status::Malformed,
        };
        Self {
            status,
            words: observation.raw_words().copied(),
        }
    }
}

#[derive(Serialize)]
struct Record {
    schema: &'static str,
    pid: u32,
    sequence: u8,
    status: Status,
    words: Option<[String; 22]>,
}

#[derive(Debug, thiserror::Error)]
enum JournalError {
    #[error("exception observation journal I/O failed")]
    Io(#[from] std::io::Error),
    #[error("exception observation journal serialization failed")]
    Serialization(#[from] serde_json::Error),
    #[error("exception observation journal budget exceeded")]
    Budget,
    #[error("exception observation journal destination is not a new private regular file")]
    Destination,
    #[error("exception observation clock regressed")]
    Clock,
    #[error("exception observation sample is inconsistent")]
    Sample,
    #[error("exception observation failed")]
    Observation(#[source] MachineError),
    #[error("exception observation and journal both failed")]
    Completion {
        #[source]
        operation: MachineError,
        journal: Box<JournalError>,
    },
}

struct Journal {
    file: Option<File>,
    sequence: u8,
    last: Option<Duration>,
    started: Instant,
}

impl Journal {
    fn disabled() -> Self {
        Self {
            file: None,
            sequence: 0,
            last: None,
            started: Instant::now(),
        }
    }

    fn from_environment() -> Result<Self, JournalError> {
        match SystemEnv.var_os("SANDBOX_COLD_EXCEPTION_PATH") {
            Some(path) => Self::open(Path::new(&path)),
            None => Ok(Self::disabled()),
        }
    }

    fn open(path: &Path) -> Result<Self, JournalError> {
        if !path.is_absolute() {
            return Err(JournalError::Destination);
        }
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
            if metadata.nlink() != 1 || metadata.mode() & 0o777 != 0o600 {
                return Err(JournalError::Destination);
            }
        }
        Ok(Self {
            file: Some(file),
            sequence: 0,
            last: None,
            started: Instant::now(),
        })
    }

    fn record(&mut self, sample: Sample) -> Result<(), JournalError> {
        if matches!(sample.status, Status::Available) != sample.words.is_some() {
            return Err(JournalError::Sample);
        }
        let Some(file) = self.file.as_mut() else { return Ok(()) };
        let bytes = serde_json::to_vec(&Record {
            schema: "standalone-exception-retirement-v1",
            pid: std::process::id(),
            sequence: self.sequence + 1,
            status: sample.status,
            words: sample.words.map(|words| words.map(|word| word.to_string())),
        })?;
        if bytes.len() + 1 > MAX_RECORD_BYTES {
            return Err(JournalError::Budget);
        }
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.flush()?;
        self.sequence += 1;
        Ok(())
    }

    fn sample_at(
        &mut self,
        elapsed: Duration,
        read: impl FnOnce() -> Result<Sample, MachineError>,
    ) -> Result<(), JournalError> {
        if self.file.is_none() || self.sequence >= MAX_RECORDS {
            return Ok(());
        }
        if let Some(last) = self.last {
            let delta = elapsed.checked_sub(last).ok_or(JournalError::Clock)?;
            if delta < MIN_INTERVAL {
                return Ok(());
            }
        }
        let result = read();
        let sample = match &result {
            Ok(sample) => *sample,
            Err(error) => Sample::failure(error),
        };
        let written = self.record(sample);
        if written.is_ok() {
            self.last = Some(elapsed);
        }
        match (result, written) {
            (Ok(_), Ok(())) => Ok(()),
            (Err(operation), Ok(())) => Err(JournalError::Observation(operation)),
            (Ok(_), Err(journal)) => Err(journal),
            (Err(operation), Err(journal)) => Err(JournalError::Completion {
                operation,
                journal: Box::new(journal),
            }),
        }
    }

    fn sample(&mut self, machine: &mut Machine) -> Result<(), JournalError> {
        if self.file.is_none() || self.sequence >= MAX_RECORDS {
            return Ok(());
        }
        self.sample_at(self.started.elapsed(), || {
            machine.exception_retirement_observation().map(Sample::from)
        })
    }
}

#[derive(Default)]
pub(super) struct FirstShellObservation {
    journal: Option<Journal>,
}

impl FirstShellObservation {
    pub(super) fn after_operation(&mut self, machine: &mut Machine, operation: TestResult) -> TestResult {
        self.after_operation_using(operation, Journal::from_environment, |journal| journal.sample(machine))
    }

    fn after_operation_using(
        &mut self,
        operation: TestResult,
        initialize: impl FnOnce() -> Result<Journal, JournalError>,
        sample: impl FnOnce(&mut Journal) -> Result<(), JournalError>,
    ) -> TestResult {
        operation?;
        if self.journal.is_none() {
            self.journal = Some(initialize()?);
        }
        let journal = self.journal.as_mut().ok_or(JournalError::Destination)?;
        sample(journal)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
