use std::collections::VecDeque;
use std::error::Error;
use std::io::ErrorKind;
use std::num::NonZeroU32;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::time::Duration;

use super::{
    ColdWait, ColdWaitJournal, CompletionError, Counters, JournalError, MAX_RECORD_BYTES, Outcome, Record, WaitDriver,
    WaitEvidence, wait_for_uart,
};
use crate::fixture_tests::TestResult;
use trogon_sandbox_wasm_machine::{ExecutionLocation, MachineDisposition, MachineStep};

const IDENTITY: &str = "\nDarwin arm64\n";
const COMMAND: &[u8] = b"\runame -s -m\r";
const CANARY: &str = "SYNTHETIC_PRIVATE_ERROR_AND_GUEST_CANARY";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("SYNTHETIC_PRIVATE_ERROR_AND_GUEST_CANARY {0:?}")]
struct SyntheticError(Boundary);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Boundary {
    TraceOpen,
    Step,
    Tick,
    Location,
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    OpenTrace,
    Step(u32),
    Capture(usize),
    Tick,
    Write(Vec<u8>),
    TraceFailure,
    RetainFailure,
}

struct FakeDriver {
    batches: VecDeque<MachineStep>,
    now: Duration,
    retired: u64,
    events: Vec<Event>,
    trace_open_error: bool,
    step_error: bool,
    capture_error: bool,
    tick_error: bool,
    location_error: bool,
    write_error: bool,
    writes_enabled: bool,
    retry: Duration,
    location_calls: usize,
}

impl FakeDriver {
    fn new(batches: Vec<MachineStep>) -> Self {
        Self {
            batches: batches.into(),
            now: Duration::ZERO,
            retired: 0,
            events: Vec::new(),
            trace_open_error: false,
            step_error: false,
            capture_error: false,
            tick_error: false,
            location_error: false,
            write_error: false,
            writes_enabled: false,
            retry: Duration::ZERO,
            location_calls: 0,
        }
    }

    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.events.push(Event::Write(bytes.to_vec()));
        if self.write_error {
            Err(std::io::Error::new(ErrorKind::PermissionDenied, CANARY))
        } else {
            Ok(())
        }
    }
}

impl WaitDriver for FakeDriver {
    fn elapsed(&self) -> Duration {
        self.now
    }
    fn open_trace(&mut self) -> TestResult {
        self.events.push(Event::OpenTrace);
        if self.trace_open_error {
            Err(SyntheticError(Boundary::TraceOpen).into())
        } else {
            Ok(())
        }
    }
    fn step(&mut self, budget: NonZeroU32) -> Result<MachineStep, Box<dyn Error>> {
        self.events.push(Event::Step(budget.get()));
        if self.step_error {
            return Err(SyntheticError(Boundary::Step).into());
        }
        self.now += Duration::from_secs(1);
        self.retired += u64::from(budget.get());
        self.batches
            .pop_front()
            .ok_or_else(|| SyntheticError(Boundary::Step).into())
    }
    fn capture(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.events.push(Event::Capture(bytes.len()));
        if self.capture_error {
            Err(std::io::Error::new(ErrorKind::BrokenPipe, CANARY))
        } else {
            Ok(())
        }
    }
    fn location(&mut self) -> Result<ExecutionLocation, Box<dyn Error>> {
        self.location_calls += 1;
        if self.location_error {
            return Err(SyntheticError(Boundary::Location).into());
        }
        Ok(ExecutionLocation {
            program_counter: 0x1234,
            instructions: self.retired,
            instruction: None,
        })
    }
    fn tick(&mut self, evidence: &mut WaitEvidence) -> TestResult {
        self.events.push(Event::Tick);
        if self.tick_error {
            return Err(SyntheticError(Boundary::Tick).into());
        }
        if self.writes_enabled && self.now >= self.retry {
            evidence.write(COMMAND, |bytes| self.write(bytes))?;
            self.retry = self.now + Duration::from_secs(4);
        }
        Ok(())
    }
    fn trace_write_failed(&mut self, _: &std::io::Error) {
        self.events.push(Event::TraceFailure);
    }
    fn retain_failure(&mut self) {
        self.events.push(Event::RetainFailure);
    }
}

fn batch(console: &[u8], disposition: MachineDisposition) -> MachineStep {
    MachineStep {
        console: console.to_vec(),
        disposition,
    }
}

fn run(driver: &mut FakeDriver, enabled: bool, limit: u64) -> (TestResult, WaitEvidence) {
    let mut evidence = WaitEvidence::new(enabled);
    let result = wait_for_uart(driver, IDENTITY, Duration::from_secs(limit), &mut evidence);
    (result, evidence)
}

fn encode(evidence: &WaitEvidence, wait: ColdWait) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&Record {
        schema: "standalone-cold-wait-v1",
        pid: std::process::id(),
        sequence: 1,
        wait,
        outcome: evidence.outcome,
        counters: &evidence.counters,
        marker_bits: evidence.marker_bits,
    })
}

#[test]
fn cold_wait_actual_driver_enabled_disabled_guest_call_order_and_receipt_parity() -> TestResult {
    fn driver() -> FakeDriver {
        let mut result = FakeDriver::new(vec![
            batch(COMMAND, MachineDisposition::Runnable),
            batch(b"\nDarwin ar", MachineDisposition::Idle),
            batch(b"m64\r\n", MachineDisposition::Runnable),
        ]);
        result.writes_enabled = true;
        result
    }
    let (mut disabled, mut enabled) = (driver(), driver());
    let (disabled_result, disabled_evidence) = run(&mut disabled, false, 10);
    let (enabled_result, evidence) = run(&mut enabled, true, 10);
    disabled_result?;
    enabled_result?;
    assert_eq!(disabled.events, enabled.events);
    assert_eq!(
        enabled.events,
        vec![
            Event::OpenTrace,
            Event::Step(300_000),
            Event::Capture(COMMAND.len()),
            Event::Tick,
            Event::Write(COMMAND.to_vec()),
            Event::Step(300_000),
            Event::Capture(10),
            Event::Tick,
            Event::Step(300_000),
            Event::Capture(5)
        ]
    );
    assert_eq!(disabled.location_calls, 0);
    assert_eq!(enabled.location_calls, 3);
    assert_eq!(disabled_evidence.counters.steps_called, 0);
    assert_eq!(evidence.outcome, Outcome::Matched);
    assert_eq!(evidence.marker_bits, (1 << 7) | (1 << 8));
    assert_eq!(evidence.counters.steps_called, 3);
    assert_eq!(evidence.counters.steps_returned, 3);
    assert_eq!(evidence.counters.runnable_batches, 2);
    assert_eq!(evidence.counters.idle_batches, 1);
    assert_eq!(evidence.counters.halted_batches, 0);
    assert_eq!(evidence.counters.writes_called, 1);
    assert_eq!(evidence.counters.writes_returned, 1);
    assert_eq!(evidence.counters.write_bytes_returned, COMMAND.len() as u64);
    assert_eq!(evidence.counters.retired_first, Some(300_000));
    assert_eq!(evidence.counters.retired_last, Some(900_000));
    assert_eq!(evidence.counters.retired_samples, 3);
    Ok(())
}

#[test]
fn cold_wait_repeated_echo_is_not_execution_and_cadence_is_unchanged() {
    fn driver() -> FakeDriver {
        let mut result = FakeDriver::new((0..10).map(|_| batch(COMMAND, MachineDisposition::Runnable)).collect());
        result.writes_enabled = true;
        result
    }
    let (mut disabled, mut enabled) = (driver(), driver());
    let (disabled_result, _) = run(&mut disabled, false, 10);
    let (enabled_result, evidence) = run(&mut enabled, true, 10);
    assert!(disabled_result.is_err());
    assert!(enabled_result.is_err());
    assert_eq!(disabled.events, enabled.events);
    assert_eq!(evidence.outcome, Outcome::TimedOut);
    assert_eq!(evidence.marker_bits, 1 << 7);
    assert_eq!(evidence.counters.writes_called, 3);
    assert_eq!(evidence.counters.writes_returned, 3);
    assert_eq!(evidence.counters.retired_samples, 10);
    assert_eq!(evidence.counters.retired_last, Some(3_000_000));
}

#[test]
fn cold_wait_halted_reuses_original_location_and_trace_error_precedence() {
    for enabled in [false, true] {
        let mut driver = FakeDriver::new(vec![batch(b"unrelated", MachineDisposition::Halted { reason: 2 })]);
        driver.capture_error = true;
        let (result, evidence) = run(&mut driver, enabled, 10);
        assert!(result.is_err());
        assert_eq!(evidence.outcome, Outcome::Halted);
        assert_eq!(driver.location_calls, 1);
        assert_eq!(
            driver.events,
            vec![
                Event::OpenTrace,
                Event::Step(300_000),
                Event::Capture(9),
                Event::TraceFailure,
                Event::RetainFailure
            ]
        );
        assert_eq!(evidence.counters.halted_batches, u64::from(enabled));
        assert_eq!(evidence.counters.retired_samples, u64::from(enabled));
    }
    let mut driver = FakeDriver::new(vec![batch(
        IDENTITY.as_bytes(),
        MachineDisposition::Halted { reason: 2 },
    )]);
    let (result, evidence) = run(&mut driver, true, 10);
    assert!(result.is_ok());
    assert_eq!(evidence.outcome, Outcome::Matched);
    assert_eq!(driver.location_calls, 0);
    assert!(!driver.events.contains(&Event::RetainFailure));
}

#[test]
fn cold_wait_trace_failure_on_matched_or_ordinary_batch_preserves_error() {
    for console in [IDENTITY.as_bytes(), b"unrelated"] {
        let mut driver = FakeDriver::new(vec![batch(console, MachineDisposition::Runnable)]);
        driver.capture_error = true;
        let (result, evidence) = run(&mut driver, true, 10);
        assert_eq!(evidence.outcome, Outcome::TraceWriteError);
        let error = result.err().and_then(|error| error.downcast::<std::io::Error>().ok());
        assert_eq!(error.map(|error| error.kind()), Some(ErrorKind::BrokenPipe));
        assert!(!driver.events.contains(&Event::Tick));
    }
}

#[test]
fn cold_wait_typed_errors_preserve_sources_and_failure_order() {
    for (boundary, outcome) in [
        (Boundary::TraceOpen, Outcome::TraceOpenError),
        (Boundary::Step, Outcome::StepError),
        (Boundary::Tick, Outcome::TickError),
        (Boundary::Location, Outcome::ExecutionLocationError),
    ] {
        let mut driver = FakeDriver::new(vec![batch(b"", MachineDisposition::Runnable)]);
        driver.trace_open_error = boundary == Boundary::TraceOpen;
        driver.step_error = boundary == Boundary::Step;
        driver.tick_error = boundary == Boundary::Tick;
        driver.location_error = boundary == Boundary::Location;
        let (result, evidence) = run(&mut driver, true, 1);
        assert_eq!(evidence.outcome, outcome);
        let error = result.err().and_then(|error| error.downcast::<SyntheticError>().ok());
        assert_eq!(error.map(|error| *error), Some(SyntheticError(boundary)));
        assert!(!driver.events.contains(&Event::RetainFailure));
        if boundary == Boundary::Location {
            assert!(evidence.counters.stats_unavailable);
            assert_eq!(evidence.counters.retired_samples, 0);
        }
    }
    let mut driver = FakeDriver::new(vec![batch(b"", MachineDisposition::Halted { reason: 2 })]);
    driver.location_error = true;
    let (_, evidence) = run(&mut driver, true, 1);
    assert_eq!(evidence.outcome, Outcome::ExecutionLocationError);
    assert_eq!(driver.location_calls, 1);
}

#[test]
fn cold_wait_preceding_write_error_has_zero_steps_and_tick_write_error_stays_tick_error() {
    let mut evidence = WaitEvidence::new(true);
    let mut driver = FakeDriver::new(Vec::new());
    driver.write_error = true;
    let result = evidence.write(COMMAND, |bytes| driver.write(bytes));
    assert_eq!(
        result
            .err()
            .and_then(|error| error.downcast::<std::io::Error>().ok())
            .map(|error| error.kind()),
        Some(ErrorKind::PermissionDenied)
    );
    assert_eq!(evidence.outcome, Outcome::ConsoleWriteError);
    assert_eq!(evidence.counters.steps_called, 0);
    assert_eq!(evidence.counters.writes_called, 1);
    assert_eq!(evidence.counters.writes_returned, 0);
    assert_eq!(evidence.counters.write_bytes_returned, 0);
    let mut driver = FakeDriver::new(vec![batch(b"", MachineDisposition::Runnable)]);
    driver.write_error = true;
    driver.writes_enabled = true;
    let (result, evidence) = run(&mut driver, true, 1);
    assert!(result.is_err());
    assert_eq!(evidence.outcome, Outcome::TickError);
    assert_eq!(evidence.counters.writes_called, 1);
    assert_eq!(evidence.counters.writes_returned, 0);
}

#[test]
fn cold_wait_every_fixed_literal_split_cr_overlap_and_near_miss() {
    let literals = WaitEvidence::new(true)
        .markers
        .map(|marker| (marker.literal, marker.bit));
    for (literal, expected) in literals {
        for split in 0..=literal.len() {
            let mut evidence = WaitEvidence::new(true);
            evidence.observe_batch(&batch(&literal[..split], MachineDisposition::Runnable));
            evidence.observe_batch(&batch(&literal[split..], MachineDisposition::Idle));
            assert_eq!(evidence.marker_bits, expected);
        }
        let mut evidence = WaitEvidence::new(true);
        for &byte in literal {
            evidence.observe_batch(&batch(&[byte, b'\r'], MachineDisposition::Runnable));
        }
        assert_eq!(evidence.marker_bits, expected);
        let mut evidence = WaitEvidence::new(true);
        evidence.observe_batch(&batch(&literal[..literal.len() / 2], MachineDisposition::Runnable));
        evidence.observe_batch(&batch(literal, MachineDisposition::Runnable));
        assert_eq!(evidence.marker_bits, expected);
        let mut near_miss = literal.to_vec();
        near_miss[literal.len() / 2] = 0xff;
        let mut evidence = WaitEvidence::new(true);
        evidence.observe_batch(&batch(&near_miss, MachineDisposition::Runnable));
        assert_eq!(evidence.marker_bits, 0);
    }
}

#[test]
fn cold_wait_privacy_constant_state_all_bits_and_serialized_record() -> TestResult {
    let mut evidence = WaitEvidence::new(true);
    let size = std::mem::size_of_val(&evidence);
    let literals = evidence.markers.iter().map(|marker| marker.literal).collect::<Vec<_>>();
    for literal in literals {
        evidence.observe_batch(&batch(literal, MachineDisposition::Runnable));
        evidence.observe_batch(&batch(CANARY.as_bytes(), MachineDisposition::Runnable));
    }
    for _ in 0..256 {
        evidence.observe_batch(&batch(&[0xff; 4096], MachineDisposition::Idle));
    }
    assert_eq!(evidence.marker_bits, 0x03ff);
    assert_eq!(std::mem::size_of_val(&evidence), size);
    let bytes = encode(&evidence, ColdWait::FirstShell)?;
    let text = String::from_utf8(bytes)?;
    assert!(!text.contains(CANARY));
    assert!(!text.contains("Darwin"));
    assert!(!text.contains("first-party-wasmtime-state"));
    let json: serde_json::Value = serde_json::from_str(&text)?;
    assert_eq!(json.as_object().map(|object| object.len()), Some(22));
    assert!(json.get("program_counter").is_none());
    assert!(json.get("instruction").is_none());
    Ok(())
}

#[test]
fn cold_wait_retired_zero_regression_failure_and_saturating_counters() {
    let mut evidence = WaitEvidence::new(true);
    assert_eq!(evidence.counters.retired_first, None);
    evidence.observe_retired(None);
    assert!(evidence.counters.stats_unavailable);
    evidence.observe_retired(Some(10));
    evidence.observe_retired(Some(9));
    assert_eq!(evidence.counters.retired_first, Some(10));
    assert_eq!(evidence.counters.retired_last, Some(9));
    assert_eq!(evidence.counters.retired_samples, 2);
    assert!(evidence.counters.retired_regressed);
    let c = &mut evidence.counters;
    c.steps_called = u64::MAX - 1;
    Counters::add(&mut c.steps_called, 1, &mut c.counters_saturated);
    assert_eq!(c.steps_called, u64::MAX);
    assert!(c.counters_saturated);
    Counters::add(&mut c.steps_called, 1, &mut c.counters_saturated);
    assert_eq!(c.steps_called, u64::MAX);
}

#[test]
fn cold_wait_every_outcome_and_maximal_record_fit_budget() -> TestResult {
    let mut evidence = WaitEvidence::new(true);
    evidence.counters = Counters {
        steps_called: u64::MAX,
        steps_returned: u64::MAX,
        uart_bytes: u64::MAX,
        nonempty_batches: u64::MAX,
        runnable_batches: u64::MAX,
        idle_batches: u64::MAX,
        halted_batches: u64::MAX,
        writes_called: u64::MAX,
        writes_returned: u64::MAX,
        write_bytes_returned: u64::MAX,
        retired_first: Some(u64::MAX),
        retired_last: Some(u64::MAX),
        retired_samples: u64::MAX,
        retired_regressed: true,
        stats_unavailable: true,
        counters_saturated: true,
    };
    evidence.marker_bits = 0x03ff;
    for outcome in [
        Outcome::Matched,
        Outcome::TimedOut,
        Outcome::Halted,
        Outcome::StepBudgetError,
        Outcome::TraceOpenError,
        Outcome::StepError,
        Outcome::TraceWriteError,
        Outcome::TickError,
        Outcome::ExecutionLocationError,
        Outcome::ConsoleWriteError,
    ] {
        evidence.outcome = outcome;
        let bytes = encode(&evidence, ColdWait::RestoreChecksum)?;
        assert!(bytes.len() < MAX_RECORD_BYTES);
    }
    Ok(())
}

#[test]
fn cold_wait_journal_fixed_order_budget_disabled_and_private_mode() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("wait.jsonl");
    let mut journal = ColdWaitJournal::open(&path)?;
    let mut called = false;
    assert!(
        journal
            .run(ColdWait::FileChecksum, |_| {
                called = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!called);
    for wait in [ColdWait::FirstShell, ColdWait::FileChecksum, ColdWait::RestoreChecksum] {
        journal.run(wait, |evidence| {
            evidence.outcome = Outcome::Matched;
            Ok(())
        })?;
    }
    assert!(
        journal
            .run(ColdWait::RestoreChecksum, |_| {
                called = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!called);
    let lines = std::fs::read_to_string(&path)?;
    assert_eq!(lines.lines().count(), 3);
    assert!(lines.lines().all(|line| line.len() < MAX_RECORD_BYTES));
    #[cfg(unix)]
    {
        assert_eq!(std::fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    }
    let mut disabled = ColdWaitJournal::disabled();
    disabled.run(ColdWait::FirstShell, |evidence| {
        assert!(!evidence.enabled);
        called = true;
        Ok(())
    })?;
    assert!(called);
    Ok(())
}

#[test]
fn cold_wait_journal_preserves_operation_error_and_combined_evidence_error() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("wait.jsonl");
    let mut journal = ColdWaitJournal::open(&path)?;
    let result = journal.run(ColdWait::FirstShell, |_| Err(SyntheticError(Boundary::Step).into()));
    assert_eq!(
        result
            .err()
            .and_then(|error| error.downcast::<SyntheticError>().ok())
            .map(|error| *error),
        Some(SyntheticError(Boundary::Step))
    );
    let mut called = false;
    assert!(
        journal
            .run(ColdWait::FileChecksum, |_| {
                called = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!called);
    assert!(!std::fs::read_to_string(&path)?.contains(CANARY));
    let other = dir.path().join("combined.jsonl");
    let mut journal = ColdWaitJournal::open(&other)?;
    journal.file = Some(std::fs::File::open(&other)?);
    let result = journal.run(ColdWait::FirstShell, |_| Err(SyntheticError(Boundary::Tick).into()));
    let combined = result
        .err()
        .and_then(|error| error.downcast::<CompletionError>().ok())
        .ok_or("missing combined error")?;
    assert_eq!(
        combined.operation.downcast_ref::<SyntheticError>(),
        Some(&SyntheticError(Boundary::Tick))
    );
    assert!(matches!(combined.journal, JournalError::Io(_)));
    let mut journal = ColdWaitJournal::open(&dir.path().join("success-write-fails.jsonl"))?;
    journal.file = Some(std::fs::File::open(&other)?);
    let result = journal.run(ColdWait::FirstShell, |evidence| {
        evidence.outcome = Outcome::Matched;
        Ok(())
    });
    assert!(
        result
            .err()
            .and_then(|error| error.downcast::<JournalError>().ok())
            .is_some()
    );
    Ok(())
}

#[test]
fn cold_wait_journal_destination_and_symlink_preservation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("existing");
    std::fs::write(&path, CANARY)?;
    assert!(ColdWaitJournal::open(&path).is_err());
    assert_eq!(std::fs::read_to_string(&path)?, CANARY);
    assert!(ColdWaitJournal::open(dir.path()).is_err());
    #[cfg(unix)]
    {
        let link = dir.path().join("symlink");
        std::os::unix::fs::symlink(&path, &link)?;
        assert!(ColdWaitJournal::open(&link).is_err());
        assert!(std::fs::symlink_metadata(link)?.file_type().is_symlink());
        let hardlink = dir.path().join("hardlink");
        std::fs::hard_link(&path, &hardlink)?;
        assert!(ColdWaitJournal::open(&hardlink).is_err());
        assert_eq!(std::fs::read_to_string(&path)?, CANARY);
    }
    Ok(())
}

#[test]
fn cold_wait_synthetic_producer_record_for_independent_reader() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("wait.jsonl");
    let mut journal = ColdWaitJournal::open(&path)?;
    let mut driver = FakeDriver::new(vec![batch(IDENTITY.as_bytes(), MachineDisposition::Runnable)]);
    journal.run(ColdWait::FirstShell, |evidence| {
        wait_for_uart(&mut driver, IDENTITY, Duration::from_secs(600), evidence)
    })?;
    let record = std::fs::read_to_string(&path)?;
    assert_eq!(record.lines().count(), 1);
    assert!(record.len() <= MAX_RECORD_BYTES);
    println!("TROGON_COLD_WAIT_SYNTHETIC_RECORD {}", record.trim_end());
    Ok(())
}
