use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::background_process::BackgroundProcessError;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;
use crate::child_store::Mode;

/// A machine that recognises exactly one process id.
#[derive(Default)]
struct OneLiveProcess {
    matched: AtomicUsize,
    signaled: AtomicUsize,
}

impl OneLiveProcess {
    fn matched(&self) -> usize {
        self.matched.load(Ordering::Relaxed)
    }

    fn signaled(&self) -> usize {
        self.signaled.load(Ordering::Relaxed)
    }
}

impl BackgroundProcesses for OneLiveProcess {
    fn match_token(&self, pid: &str, _expected: &ProcessInstanceToken) -> TokenMatch {
        self.matched.fetch_add(1, Ordering::Relaxed);
        if pid == "123" {
            TokenMatch::Matched
        } else {
            TokenMatch::Mismatched
        }
    }

    fn signal_process(&self, _pid: &str, _expected: &ProcessInstanceToken) -> Result<(), BackgroundProcessError> {
        self.signaled.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

fn named(name: &str) -> ManagedName {
    ManagedName::new(name).expect("a name trogonai files under")
}

fn file(capability: &mut SessionChildCapability, kind: ManagedChildKind, name: &str, body: &str) {
    let mut handle = block_on(capability.create_exclusive_file(kind, &named(name))).expect("a file trogonai may file");
    block_on(handle.write_all(body.as_bytes())).expect("a write trogonai may make");
    block_on(handle.sync()).expect("a write trogonai may settle");
}

#[test]
fn a_process_is_ended_only_when_the_machine_still_names_the_run_it_was_filed_under() {
    let root = MemoryPrivateDir::new();
    let mut capability = block_on(SessionChildCapability::init_legacy_background_routes(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/background",
        Mode::Writable,
    ))
    .expect("a directory trogonai may hold");

    file(
        &mut capability,
        ManagedChildKind::BackgroundRecords,
        "background-1.json",
        r#"{"schema_version":2,"pid":"123","process_token":"linux:00112233445566778899aabbccddeeff:123","state":"running"}"#,
    );
    file(
        &mut capability,
        ManagedChildKind::BackgroundRecords,
        "background-2.json",
        r#"{"schema_version":2,"pid":"456","process_token":"linux:00112233445566778899aabbccddeeff:456","state":"running"}"#,
    );
    file(
        &mut capability,
        ManagedChildKind::BackgroundRecords,
        "background-3.json",
        r#"{"schema_version":2,"pid":"789","process_token":null,"state":"exited"}"#,
    );
    file(
        &mut capability,
        ManagedChildKind::BackgroundRecords,
        "background-4.json",
        "not-json",
    );
    file(
        &mut capability,
        ManagedChildKind::BackgroundLogs,
        "background-1.log",
        "legacy output",
    );
    file(
        &mut capability,
        ManagedChildKind::BackgroundLogs,
        "background-2.log",
        "stale output",
    );

    let processes = OneLiveProcess::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let cancel = CancelToken::default();

    let outcome = block_on(migrate(&mut capability, &processes, &clock, &timer, &cancel, &tracer))
        .expect("a session trogonai may migrate");

    assert_eq!(processes.matched(), 2);
    assert_eq!(processes.signaled(), 1);
    assert_eq!(
        outcome,
        Outcome {
            records_removed: 4,
            logs_removed: 2,
            processes_signaled: 1,
            identities_unavailable: 0,
        }
    );

    let left = block_on(capability.iterate(ManagedChildKind::BackgroundRecords)).expect("a branch trogonai may read");
    assert_eq!(
        left.iter().map(ManagedName::as_str).collect::<Vec<_>>(),
        vec![MIGRATION_LOCK_NAME],
        "only the lock this pass took is left"
    );

    let again = block_on(migrate(&mut capability, &processes, &clock, &timer, &cancel, &tracer))
        .expect("a session trogonai may migrate");
    assert_eq!(
        again,
        Outcome::default(),
        "a second activation costs nothing and takes no lock"
    );
    assert_eq!(processes.matched(), 2, "and asks the machine nothing");
}

#[test]
fn a_machine_that_cannot_say_leaves_the_process_running_and_says_so() {
    let root = MemoryPrivateDir::new();
    let mut capability = block_on(SessionChildCapability::init_legacy_background_routes(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/background",
        Mode::Writable,
    ))
    .expect("a directory trogonai may hold");

    file(
        &mut capability,
        ManagedChildKind::BackgroundRecords,
        "background-1.json",
        r#"{"schema_version":2,"pid":"123","process_token":"linux:00112233445566778899aabbccddeeff:123","state":"running"}"#,
    );

    let processes = trogonai_harness_host::background_process::UnavailableProcesses;
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let cancel = CancelToken::default();

    let outcome = block_on(migrate(&mut capability, &processes, &clock, &timer, &cancel, &tracer))
        .expect("a session trogonai may migrate");

    assert_eq!(
        outcome,
        Outcome {
            records_removed: 1,
            logs_removed: 0,
            processes_signaled: 0,
            identities_unavailable: 1,
        },
        "the record still goes: what it named is nobody's to reap now"
    );
}
