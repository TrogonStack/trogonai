//! Epoch interruption at the public component runner boundary.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use trogonai_harness_wasmtime_host::{
    GuestShutdownUnavailable, HostState, INTERRUPTED, Interruption, run_core_with_state,
};
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::clocks::HostMonotonicClock;

const CORE_THAT_REQUESTS_INTERRUPTION_WHILE_RUNNING: &str = r#"
(component
  (import "wasi:clocks/monotonic-clock@0.3.0"
    (instance $clock
      (export "now" (func (result u64)))))
  (alias export $clock "now" (func $now))
  (core func $now-lowered (canon lower (func $now)))
  (core instance $host
    (export "now" (func $now-lowered)))
  (core module $guest
    (import "host" "now" (func $now (result i64)))
    (memory (export "memory") 1)
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      i32.const 64)
    (func (export "initialize") (param i32 i32 i32) (result i32)
      i32.const 0)
    (func (export "run") (result i32)
      call $now
      drop
      (loop $running br $running)
      i32.const 0)
    (func (export "shutdown") (result i32)
      i32.const 0))
  (core instance $guest (instantiate $guest (with "host" (instance $host))))
  (type $bytes (list u8))
  (type $maybe-bytes (option $bytes))
  (type $initialization (record (field "configuration" $maybe-bytes)))
  (type $error (enum "already-initialized" "not-initialized"
                     "invalid-configuration" "cancelled" "failed"))
  (type $result (result (error $error)))
  (func $initialize (param "options" $initialization) (result $result)
    (canon lift (core func $guest "initialize")
      (memory (core memory $guest "memory")) (realloc (core func $guest "cabi_realloc"))))
  (func $run (result $result)
    (canon lift (core func $guest "run") (memory (core memory $guest "memory"))))
  (func $shutdown (result $result)
    (canon lift (core func $guest "shutdown") (memory (core memory $guest "memory"))))
  (instance $lifecycle
    (export "lifecycle-error" (type $error))
    (export "initialization" (type $initialization))
    (export "initialize" (func $initialize))
    (export "run" (func $run))
    (export "shutdown" (func $shutdown)))
  (export "trogonstack:trogonai/core-lifecycle@0.1.0" (instance $lifecycle)))
"#;

struct InterruptOnGuestRunClock {
    interruption: Arc<Mutex<Option<Interruption>>>,
    reached_run: Arc<AtomicBool>,
    drops: Arc<AtomicUsize>,
}

impl HostMonotonicClock for InterruptOnGuestRunClock {
    fn resolution(&self) -> u64 {
        1
    }

    fn now(&self) -> u64 {
        self.reached_run.store(true, Ordering::SeqCst);
        self.interruption.lock().unwrap().as_ref().unwrap().interrupt();
        0
    }
}

impl Drop for InterruptOnGuestRunClock {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the interruption message the run reports is the contract under test"
    )
)]
#[tokio::test]
async fn an_epoch_interrupted_runner_preserves_the_run_trap_as_its_primary_cause() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("epoch-interrupted-core.wasm");
    std::fs::write(&path, wat::parse_str(CORE_THAT_REQUESTS_INTERRUPTION_WHILE_RUNNING)?)?;
    let interruption = Arc::new(Mutex::new(None));
    let reached_run = Arc::new(AtomicBool::new(false));
    let drops = Arc::new(AtomicUsize::new(0));
    let wasi = WasiCtx::builder()
        .monotonic_clock(InterruptOnGuestRunClock {
            interruption: interruption.clone(),
            reached_run: reached_run.clone(),
            drops: drops.clone(),
        })
        .build();
    let state = HostState::in_memory_with_wasi(wasi);
    *interruption.lock().unwrap() = Some(state.interruption());
    let outcome = tokio::time::timeout(Duration::from_secs(120), run_core_with_state(&path, state, None))
        .await
        .expect("the same existing interruption bound applies");
    let error = outcome.expect_err("the guest was interrupted during its active run");
    let report = format!("{error:#}");
    assert!(
        reached_run.load(Ordering::SeqCst),
        "initialize/typing failure is setup, not RED: {report}"
    );
    assert!(report.contains("core run failed"), "{report}");
    assert!(
        report.contains(INTERRUPTED),
        "the actual epoch callback must have trapped: {report}"
    );
    assert!(
        error.is::<GuestShutdownUnavailable>(),
        "an active runtime trap must explicitly report unavailable guest shutdown: {report}"
    );
    assert!(
        !report.contains("core shutdown failed"),
        "the poisoned store must not be reentered; unavailable is not a successful shutdown: {report}"
    );
    assert!(
        error.root_cause().to_string().contains(INTERRUPTED),
        "a secondary cleanup refusal must not replace the run trap as primary cause: {report}"
    );
    assert!(
        !matches!(
            error.downcast_ref::<wasmtime::Trap>(),
            Some(wasmtime::Trap::CannotEnterComponent)
        ),
        "the primary typed cause must be the original run interruption: {report}"
    );
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "the moved host clock is released before the runner returns; this is a narrow host-ownership witness"
    );
    Ok(())
}
