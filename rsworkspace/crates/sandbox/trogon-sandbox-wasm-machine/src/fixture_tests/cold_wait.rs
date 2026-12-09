use std::error::Error;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::num::NonZeroU32;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use trogon_sandbox_wasm_machine::{ExecutionLocation, MachineDisposition, MachineStep};
use trogon_std::env::{ReadEnv as _, SystemEnv};

use super::TestResult;

const MAX_RECORDS: u8 = 3;
const MAX_RECORD_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ColdWait {
    FirstShell,
    FileChecksum,
    RestoreChecksum,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Matched,
    TimedOut,
    Halted,
    StepBudgetError,
    TraceOpenError,
    StepError,
    TraceWriteError,
    TickError,
    ExecutionLocationError,
    ConsoleWriteError,
}

#[derive(Default, Serialize)]
struct Counters {
    steps_called: u64,
    steps_returned: u64,
    uart_bytes: u64,
    nonempty_batches: u64,
    runnable_batches: u64,
    idle_batches: u64,
    halted_batches: u64,
    writes_called: u64,
    writes_returned: u64,
    write_bytes_returned: u64,
    retired_first: Option<u64>,
    retired_last: Option<u64>,
    retired_samples: u64,
    retired_regressed: bool,
    stats_unavailable: bool,
    counters_saturated: bool,
}

impl Counters {
    fn add(counter: &mut u64, value: u64, saturated: &mut bool) {
        let (next, overflow) = counter.overflowing_add(value);
        *counter = if overflow { u64::MAX } else { next };
        *saturated |= overflow || *counter == u64::MAX;
    }
}

struct Marker {
    literal: &'static [u8],
    prefix: u8,
    bit: u16,
}

impl Marker {
    const fn new(literal: &'static [u8], bit: u16) -> Self {
        Self {
            literal,
            prefix: 0,
            bit,
        }
    }

    fn observe(&mut self, byte: u8) -> bool {
        while self.prefix > 0 && self.literal[usize::from(self.prefix)] != byte {
            let previous = self.prefix;
            self.prefix -= 1;
            while self.prefix > 0
                && self.literal[..usize::from(self.prefix)]
                    != self.literal[usize::from(previous - self.prefix)..usize::from(previous)]
            {
                self.prefix -= 1;
            }
        }
        if self.literal[usize::from(self.prefix)] == byte {
            self.prefix += 1;
        }
        if usize::from(self.prefix) == self.literal.len() {
            self.prefix = 0;
            return true;
        }
        false
    }
}

pub(super) struct WaitEvidence {
    enabled: bool,
    outcome: Outcome,
    counters: Counters,
    marker_bits: u16,
    markers: [Marker; 11],
}

impl WaitEvidence {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            outcome: Outcome::TickError,
            counters: Counters::default(),
            marker_bits: 0,
            markers: [
                Marker::new(b"Darwin Kernel Version", 1 << 0),
                Marker::new(b"BSD root:", 1 << 1),
                Marker::new(b"Mounted root", 1 << 2),
                Marker::new(b"launchd", 1 << 3),
                Marker::new(b"panic(", 1 << 4),
                Marker::new(b"panic:", 1 << 4),
                Marker::new(b"Library not loaded:", 1 << 5),
                Marker::new(b"Symbol not found:", 1 << 6),
                Marker::new(b"uname -s -m", 1 << 7),
                Marker::new(b"\nDarwin arm64\n", 1 << 8),
                Marker::new(b"\n2747902096 16 /tmp/first-party-wasmtime-state\n", 1 << 9),
            ],
        }
    }

    pub(super) fn disabled() -> Self {
        Self::new(false)
    }

    fn observe_batch(&mut self, batch: &MachineStep) {
        if !self.enabled {
            return;
        }
        let c = &mut self.counters;
        Counters::add(&mut c.steps_returned, 1, &mut c.counters_saturated);
        Counters::add(&mut c.uart_bytes, batch.console.len() as u64, &mut c.counters_saturated);
        if !batch.console.is_empty() {
            Counters::add(&mut c.nonempty_batches, 1, &mut c.counters_saturated);
        }
        let counter = match batch.disposition {
            MachineDisposition::Runnable => &mut c.runnable_batches,
            MachineDisposition::Idle => &mut c.idle_batches,
            MachineDisposition::Halted { .. } => &mut c.halted_batches,
        };
        Counters::add(counter, 1, &mut c.counters_saturated);
        for &byte in &batch.console {
            if byte == b'\r' {
                continue;
            }
            for marker in &mut self.markers {
                if self.marker_bits & marker.bit == 0 && marker.observe(byte) {
                    self.marker_bits |= marker.bit;
                }
            }
        }
    }

    fn observe_retired(&mut self, sample: Option<u64>) {
        if !self.enabled {
            return;
        }
        let c = &mut self.counters;
        let Some(instructions) = sample else {
            c.stats_unavailable = true;
            return;
        };
        c.retired_regressed |= c.retired_last.is_some_and(|previous| instructions < previous);
        c.retired_first.get_or_insert(instructions);
        c.retired_last = Some(instructions);
        Counters::add(&mut c.retired_samples, 1, &mut c.counters_saturated);
    }

    pub(super) fn write<E: Error + 'static>(
        &mut self,
        input: &[u8],
        write: impl FnOnce(&[u8]) -> Result<(), E>,
    ) -> TestResult {
        if self.enabled {
            let c = &mut self.counters;
            Counters::add(&mut c.writes_called, 1, &mut c.counters_saturated);
        }
        match write(input) {
            Ok(()) => {
                if self.enabled {
                    let c = &mut self.counters;
                    Counters::add(&mut c.writes_returned, 1, &mut c.counters_saturated);
                    Counters::add(
                        &mut c.write_bytes_returned,
                        input.len() as u64,
                        &mut c.counters_saturated,
                    );
                }
                Ok(())
            }
            Err(error) => {
                self.outcome = Outcome::ConsoleWriteError;
                Err(Box::new(error))
            }
        }
    }
}

#[derive(Serialize)]
struct Record<'a> {
    schema: &'static str,
    pid: u32,
    sequence: u8,
    wait: ColdWait,
    outcome: Outcome,
    #[serde(flatten)]
    counters: &'a Counters,
    marker_bits: u16,
}

#[derive(Debug, thiserror::Error)]
enum JournalError {
    #[error("cold wait evidence I/O failed")]
    Io(#[from] std::io::Error),
    #[error("cold wait evidence serialization failed")]
    Serialization(#[from] serde_json::Error),
    #[error("cold wait evidence budget or order exceeded")]
    Budget,
    #[error("cold wait evidence destination is not a new regular file")]
    Destination,
}

#[derive(Debug, thiserror::Error)]
#[error("cold wait operation and evidence both failed")]
struct CompletionError {
    #[source]
    operation: Box<dyn Error>,
    journal: JournalError,
}

pub(super) struct ColdWaitJournal {
    file: Option<File>,
    sequence: u8,
    failed: bool,
}

impl ColdWaitJournal {
    pub(super) fn from_environment() -> Result<Self, Box<dyn Error>> {
        match SystemEnv.var_os("SANDBOX_COLD_WAIT_PATH") {
            Some(path) => Ok(Self::open(Path::new(&path))?),
            None => Ok(Self::disabled()),
        }
    }

    fn disabled() -> Self {
        Self {
            file: None,
            sequence: 0,
            failed: false,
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
            failed: false,
        })
    }

    fn record(&mut self, wait: ColdWait, evidence: &WaitEvidence) -> Result<(), JournalError> {
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        let bytes = serde_json::to_vec(&Record {
            schema: "standalone-cold-wait-v1",
            pid: std::process::id(),
            sequence: self.sequence + 1,
            wait,
            outcome: evidence.outcome,
            counters: &evidence.counters,
            marker_bits: evidence.marker_bits,
        })?;
        if bytes.len() + 1 > MAX_RECORD_BYTES {
            return Err(JournalError::Budget);
        }
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.flush()?;
        self.sequence += 1;
        self.failed = evidence.outcome != Outcome::Matched;
        Ok(())
    }

    pub(super) fn run(&mut self, wait: ColdWait, action: impl FnOnce(&mut WaitEvidence) -> TestResult) -> TestResult {
        if self.file.is_some() {
            let expected = [ColdWait::FirstShell, ColdWait::FileChecksum, ColdWait::RestoreChecksum];
            if self.sequence >= MAX_RECORDS || self.failed || expected[usize::from(self.sequence)] != wait {
                return Err(JournalError::Budget.into());
            }
        }
        let mut evidence = WaitEvidence::new(self.file.is_some());
        let result = action(&mut evidence);
        match (result, self.record(wait, &evidence)) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(operation), Ok(())) => Err(operation),
            (Ok(()), Err(journal)) => Err(journal.into()),
            (Err(operation), Err(journal)) => Err(CompletionError { operation, journal }.into()),
        }
    }
}

pub(super) trait WaitDriver {
    fn elapsed(&self) -> Duration;
    fn open_trace(&mut self) -> TestResult;
    fn step(&mut self, budget: NonZeroU32) -> Result<MachineStep, Box<dyn Error>>;
    fn capture(&mut self, bytes: &[u8]) -> std::io::Result<()>;
    fn location(&mut self) -> Result<ExecutionLocation, Box<dyn Error>>;
    fn tick(&mut self, evidence: &mut WaitEvidence) -> TestResult;
    fn trace_write_failed(&mut self, error: &std::io::Error);
    fn retain_failure(&mut self);
}

fn classified<T>(
    result: Result<T, Box<dyn Error>>,
    evidence: &mut WaitEvidence,
    outcome: Outcome,
) -> Result<T, Box<dyn Error>> {
    result.inspect_err(|_| evidence.outcome = outcome)
}

pub(super) fn wait_for_uart(
    driver: &mut impl WaitDriver,
    receipt: &str,
    limit: Duration,
    evidence: &mut WaitEvidence,
) -> TestResult {
    classified(driver.open_trace(), evidence, Outcome::TraceOpenError)?;
    let mut output = Vec::new();
    let mut total = 0u64;
    while driver.elapsed() < limit {
        let budget = classified(
            NonZeroU32::new(300_000).ok_or_else(|| "step budget".into()),
            evidence,
            Outcome::StepBudgetError,
        )?;
        if evidence.enabled {
            let c = &mut evidence.counters;
            Counters::add(&mut c.steps_called, 1, &mut c.counters_saturated);
        }
        let batch = classified(driver.step(budget), evidence, Outcome::StepError)?;
        let captured = driver.capture(&batch.console);
        evidence.observe_batch(&batch);
        if evidence.enabled && !matches!(batch.disposition, MachineDisposition::Halted { .. }) {
            evidence.observe_retired(driver.location().ok().map(|location| location.instructions));
        }
        total += batch.console.len() as u64;
        output.extend(batch.console.into_iter().filter(|b| *b != b'\r'));
        if output.windows(receipt.len()).any(|w| w == receipt.as_bytes()) {
            classified(captured.map_err(Into::into), evidence, Outcome::TraceWriteError)?;
            evidence.outcome = Outcome::Matched;
            return Ok(());
        }
        if matches!(batch.disposition, MachineDisposition::Halted { .. }) {
            if let Err(error) = captured {
                driver.trace_write_failed(&error);
            }
            let location = classified(driver.location(), evidence, Outcome::ExecutionLocationError)?;
            evidence.observe_retired(Some(location.instructions));
            let failure = format!("guest halted at {}", location);
            driver.retain_failure();
            evidence.outcome = Outcome::Halted;
            return Err(failure.into());
        }
        classified(captured.map_err(Into::into), evidence, Outcome::TraceWriteError)?;
        let discard = output.len().saturating_sub(receipt.len() - 1);
        output.drain(..discard);
        classified(driver.tick(evidence), evidence, Outcome::TickError)?;
    }
    let location = classified(driver.location(), evidence, Outcome::ExecutionLocationError)?;
    let failure = format!(
        "timed out waiting for {receipt:?} after {total} UART bytes at {}",
        location
    );
    driver.retain_failure();
    evidence.outcome = Outcome::TimedOut;
    Err(failure.into())
}

#[cfg(test)]
mod tests;
