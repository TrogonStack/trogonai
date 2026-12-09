use super::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn zero_sample() -> Sample {
    let mut words = [0_i64; 22];
    words[0] = 1;
    Sample::available(words)
}

#[test]
fn exception_journal_first_due_sample_invokes_reader_and_writes_one_bounded_record() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("exceptions.jsonl");
    let mut journal = Journal::open(&path)?;
    let calls = Cell::new(0);
    let sample = zero_sample();
    assert_eq!(sample.words.as_ref().map(|words| words[0]), Some(1));
    journal.sample_at(Duration::ZERO, || {
        calls.set(calls.get() + 1);
        Ok(sample)
    })?;
    assert_eq!(calls.get(), 1);
    let bytes = std::fs::read(path)?;
    assert!(bytes.ends_with(b"\n"));
    assert!(bytes.len() <= 1024);
    assert_eq!(bytes.iter().filter(|byte| **byte == b'\n').count(), 1);
    let row: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(row["schema"], "standalone-exception-retirement-v1");
    assert_eq!(row["pid"], std::process::id());
    assert_eq!(row["sequence"], 1);
    assert_eq!(row["status"], "available");
    assert_eq!(row["words"].as_array().map(Vec::len), Some(22));
    Ok(())
}

#[test]
fn exception_journal_disabled_cadence_and_cap_never_perform_extra_reads() -> TestResult {
    let calls = Cell::new(0);
    let read = || {
        calls.set(calls.get() + 1);
        Ok(zero_sample())
    };
    let mut disabled = Journal::disabled();
    disabled.sample_at(Duration::ZERO, read)?;
    assert_eq!(calls.get(), 0);
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("exceptions.jsonl");
    let mut journal = Journal::open(&path)?;
    journal.sample_at(Duration::ZERO, read)?;
    journal.sample_at(Duration::from_millis(4999), read)?;
    assert_eq!(calls.get(), 1);
    for index in 1..120 {
        journal.sample_at(Duration::from_secs(index * 5), read)?;
    }
    journal.sample_at(Duration::from_secs(600), read)?;
    journal.sample_at(Duration::MAX, read)?;
    assert_eq!(calls.get(), 120);
    let bytes = std::fs::read(path)?;
    assert_eq!(bytes.iter().filter(|byte| **byte == b'\n').count(), 120);
    assert!(bytes.len() <= 120 * 1024);
    for (index, line) in bytes.split_inclusive(|byte| *byte == b'\n').enumerate() {
        assert!(line.len() <= 1024);
        let row: serde_json::Value = serde_json::from_slice(line)?;
        assert_eq!(row["sequence"], (index + 1) as u64);
    }
    Ok(())
}

#[test]
fn exception_journal_does_not_catch_up_or_reset_a_regressed_clock() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("exceptions.jsonl");
    let mut journal = Journal::open(&path)?;
    let calls = Cell::new(0);
    let read = || {
        calls.set(calls.get() + 1);
        Ok(zero_sample())
    };
    journal.sample_at(Duration::ZERO, read)?;
    journal.sample_at(Duration::from_secs(20), read)?;
    journal.sample_at(Duration::from_secs(24), read)?;
    assert_eq!(calls.get(), 2);
    assert!(matches!(
        journal.sample_at(Duration::from_secs(19), read),
        Err(JournalError::Clock)
    ));
    assert_eq!(calls.get(), 2);
    journal.sample_at(Duration::from_secs(25), read)?;
    assert_eq!(calls.get(), 3);
    Ok(())
}

#[test]
fn exception_journal_strings_preserve_signed_i64_bits_without_coercion() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("exceptions.jsonl");
    let mut journal = Journal::open(&path)?;
    let mut words = [0_i64; 22];
    words[0] = 1 | (16 << 16);
    words[1] = i64::MIN;
    words[5] = i64::MAX;
    journal.sample_at(Duration::ZERO, || Ok(Sample::available(words)))?;
    let row: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
    assert_eq!(row["words"][1], i64::MIN.to_string());
    assert_eq!(row["words"][5], i64::MAX.to_string());
    assert_eq!(row["words"][6], "0");
    Ok(())
}

#[test]
fn exception_journal_existing_symlink_hardlink_and_relative_destinations_refuse() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("exceptions.jsonl");
    let _journal = Journal::open(&path)?;
    assert!(Journal::open(&path).is_err());
    assert!(matches!(
        Journal::open(Path::new("relative")),
        Err(JournalError::Destination)
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        assert_eq!(std::fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        let link = directory.path().join("link");
        symlink(&path, &link)?;
        assert!(Journal::open(&link).is_err());
        let hard = directory.path().join("hard");
        std::fs::hard_link(&path, &hard)?;
        assert!(Journal::open(&hard).is_err());
    }
    Ok(())
}

#[test]
fn exception_journal_fatal_records_are_fixed_null_and_preserve_both_errors() -> TestResult {
    for (error, status) in [
        (MachineError::ExceptionRetirementFuel, "fuel_error"),
        (MachineError::ExceptionRetirementOutOfFuel, "fuel_exhausted"),
        (MachineError::ExceptionRetirementExecution, "execution_error"),
    ] {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("exceptions.jsonl");
        let mut journal = Journal::open(&path)?;
        assert!(matches!(
            journal.sample_at(Duration::ZERO, || Err(error)),
            Err(JournalError::Observation(_))
        ));
        let row: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
        assert_eq!(row["status"], status);
        assert!(row["words"].is_null());
    }
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("exceptions.jsonl");
    let mut journal = Journal::open(&path)?;
    journal.file = Some(File::open(&path)?);
    let error = journal.sample_at(Duration::ZERO, || Err(MachineError::ExceptionRetirementOutOfFuel));
    assert!(matches!(
        error,
        Err(JournalError::Completion {
            operation: MachineError::ExceptionRetirementOutOfFuel,
            ..
        })
    ));
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("synthetic operation failure")]
struct OriginalOperation;

#[test]
fn exception_journal_original_operation_error_precedes_initialization_and_diagnostic_error() -> TestResult {
    let calls = Cell::new(0);
    let mut observation = FirstShellObservation::default();
    let error = observation
        .after_operation_using(
            Err(Box::new(OriginalOperation)),
            || {
                calls.set(calls.get() + 1);
                Err(JournalError::Destination)
            },
            |_| {
                calls.set(calls.get() + 1);
                Err(JournalError::Observation(MachineError::ExceptionRetirementOutOfFuel))
            },
        )
        .err()
        .ok_or("original operation error expected")?;
    assert!(error.downcast_ref::<OriginalOperation>().is_some());
    assert_eq!(calls.get(), 0);
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum Failure {
    None,
    Trace,
    Step,
    Capture,
    Tick,
    Halt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    Trace,
    Step(u32),
    Capture,
    Write,
    Location,
    Retain,
    Diagnostic,
}

struct Driver {
    events: Rc<RefCell<Vec<Event>>>,
    observation: FirstShellObservation,
    path: std::path::PathBuf,
    enabled: bool,
    failure: Failure,
    elapsed: Duration,
    steps: u32,
}

impl super::super::cold_wait::WaitDriver for Driver {
    fn elapsed(&self) -> Duration {
        self.elapsed
    }
    fn open_trace(&mut self) -> TestResult {
        self.events.borrow_mut().push(Event::Trace);
        if matches!(self.failure, Failure::Trace) {
            return Err(Box::new(OriginalOperation));
        }
        Ok(())
    }
    fn step(
        &mut self,
        budget: std::num::NonZeroU32,
    ) -> Result<trogon_sandbox_wasm_machine::MachineStep, Box<dyn std::error::Error>> {
        self.events.borrow_mut().push(Event::Step(budget.get()));
        if matches!(self.failure, Failure::Step) {
            return Err(Box::new(OriginalOperation));
        }
        self.steps += 1;
        self.elapsed += Duration::from_secs(1);
        Ok(trogon_sandbox_wasm_machine::MachineStep {
            console: if self.steps == 2 {
                b"\nready\n".to_vec()
            } else {
                b"echo".to_vec()
            },
            disposition: if matches!(self.failure, Failure::Halt) {
                trogon_sandbox_wasm_machine::MachineDisposition::Halted { reason: 1 }
            } else {
                trogon_sandbox_wasm_machine::MachineDisposition::Runnable
            },
        })
    }
    fn capture(&mut self, _: &[u8]) -> std::io::Result<()> {
        self.events.borrow_mut().push(Event::Capture);
        if matches!(self.failure, Failure::Capture) {
            return Err(std::io::Error::other(OriginalOperation));
        }
        Ok(())
    }
    fn location(&mut self) -> Result<trogon_sandbox_wasm_machine::ExecutionLocation, Box<dyn std::error::Error>> {
        self.events.borrow_mut().push(Event::Location);
        Err(Box::new(OriginalOperation))
    }
    fn tick(&mut self, _: &mut super::super::cold_wait::WaitEvidence) -> TestResult {
        self.events.borrow_mut().push(Event::Write);
        let operation: TestResult = if matches!(self.failure, Failure::Tick) {
            Err(Box::new(OriginalOperation))
        } else {
            Ok(())
        };
        let events = self.events.clone();
        let enabled = self.enabled;
        let path = self.path.clone();
        self.observation.after_operation_using(
            operation,
            || {
                if enabled {
                    Journal::open(&path)
                } else {
                    Ok(Journal::disabled())
                }
            },
            |journal| {
                journal.sample_at(self.elapsed, || {
                    events.borrow_mut().push(Event::Diagnostic);
                    Ok(zero_sample())
                })
            },
        )
    }
    fn trace_write_failed(&mut self, _: &std::io::Error) {}
    fn retain_failure(&mut self) {
        self.events.borrow_mut().push(Event::Retain);
    }
}

#[test]
fn exception_journal_actual_wait_driver_preserves_guest_order_and_all_early_failure_precedence() -> TestResult {
    for failure in [
        Failure::None,
        Failure::Trace,
        Failure::Step,
        Failure::Capture,
        Failure::Tick,
        Failure::Halt,
    ] {
        let directory = tempfile::tempdir()?;
        let mut guest_orders = Vec::new();
        for enabled in [false, true] {
            let events = Rc::new(RefCell::new(Vec::new()));
            let mut driver = Driver {
                events: events.clone(),
                observation: FirstShellObservation::default(),
                path: directory
                    .path()
                    .join(if enabled { "enabled.jsonl" } else { "disabled.jsonl" }),
                enabled,
                failure,
                elapsed: Duration::ZERO,
                steps: 0,
            };
            let mut evidence = super::super::cold_wait::WaitEvidence::disabled();
            let result = super::super::cold_wait::wait_for_uart(
                &mut driver,
                "\nready\n",
                Duration::from_secs(10),
                &mut evidence,
            );
            assert_eq!(result.is_ok(), matches!(failure, Failure::None));
            let observed = events.borrow();
            let diagnostics = observed.iter().filter(|event| **event == Event::Diagnostic).count();
            assert_eq!(diagnostics, usize::from(enabled && matches!(failure, Failure::None)));
            guest_orders.push(
                observed
                    .iter()
                    .copied()
                    .filter(|event| *event != Event::Diagnostic)
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(guest_orders[0], guest_orders[1]);
    }
    Ok(())
}

#[test]
fn exception_journal_exports_bounded_producer_format_fixtures() -> TestResult {
    use sha2::{Digest as _, Sha256};
    use trogon_std::env::{ReadEnv as _, SystemEnv};

    let temporary = tempfile::tempdir()?;
    let directory = match SystemEnv.var_os("SANDBOX_EXCEPTION_JOURNAL_FIXTURE_DIR") {
        Some(path) => {
            let path = std::path::PathBuf::from(path);
            let mut options = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                options.mode(0o700);
            }
            options.create(&path)?;
            path
        }
        None => temporary.path().to_path_buf(),
    };
    let mut available = Journal::open(&directory.join("available.jsonl"))?;
    available.sample_at(Duration::ZERO, || Ok(zero_sample()))?;
    let mut words = [0_i64; 22];
    words[0] = 1;
    words[1] = 5;
    words[5] = 5;
    available.sample_at(Duration::from_secs(5), || Ok(Sample::available(words)))?;

    let mut unavailable = Journal::open(&directory.join("unavailable.jsonl"))?;
    unavailable.sample_at(Duration::ZERO, || {
        Ok(Sample {
            status: Status::MissingExport,
            words: None,
        })
    })?;
    unavailable.sample_at(Duration::from_secs(5), || {
        Ok(Sample {
            status: Status::NoMachine,
            words: None,
        })
    })?;

    for (name, error) in [
        ("fuel-error.jsonl", MachineError::ExceptionRetirementFuel),
        ("fuel-exhausted.jsonl", MachineError::ExceptionRetirementOutOfFuel),
        ("execution-error.jsonl", MachineError::ExceptionRetirementExecution),
    ] {
        let mut journal = Journal::open(&directory.join(name))?;
        assert!(matches!(
            journal.sample_at(Duration::ZERO, || Err(error)),
            Err(JournalError::Observation(_))
        ));
    }

    let mut boundary = Journal::open(&directory.join("boundaries.jsonl"))?;
    let mut words = [0_i64; 22];
    words[0] = 1 | (16 << 16);
    words[1] = i64::MIN;
    words[5] = i64::MIN;
    words[13] = i64::MAX;
    boundary.sample_at(Duration::ZERO, || Ok(Sample::available(words)))?;
    words[1] = -1;
    words[5] = -1;
    boundary.sample_at(Duration::from_secs(5), || Ok(Sample::available(words)))?;

    let mut files = std::collections::BTreeMap::new();
    for name in [
        "available.jsonl",
        "unavailable.jsonl",
        "fuel-error.jsonl",
        "fuel-exhausted.jsonl",
        "execution-error.jsonl",
        "boundaries.jsonl",
    ] {
        let bytes = std::fs::read(directory.join(name))?;
        assert!(bytes.len() <= 2 * 1024 && bytes.ends_with(b"\n"));
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            assert!(line.len() <= 1024);
            let row: serde_json::Value = serde_json::from_slice(line)?;
            assert_eq!(row["pid"], std::process::id());
        }
        files.insert(
            name,
            serde_json::json!({"sha256": hex::encode(Sha256::digest(&bytes)), "bytes": bytes.len()}),
        );
    }
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schema": "synthetic-exception-journal-format-fixtures-v1",
        "pid": std::process::id(),
        "files": files,
        "actual_guest_or_module_executed": false,
        "fixture_scope": "real_bounded_journal_serialization_only"
    }))?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    options
        .open(directory.join("producer-manifest.json"))?
        .write_all(&manifest)?;
    Ok(())
}
