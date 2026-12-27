use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::Notify;
use trogonai_harness_wasmtime_host::{EpochTicker, EpochWorkerObserver, HostState, engine, store};

#[derive(Default)]
struct Worker {
    started: AtomicUsize,
    stopped: AtomicUsize,
    ready: Notify,
}

impl EpochWorkerObserver for Worker {
    fn started(&self) {
        self.started.fetch_add(1, Ordering::SeqCst);
        self.ready.notify_one();
    }

    fn stopped(&self) {
        self.stopped.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn repeated_epoch_workers_join_after_guest_return_trap_and_shutdown_without_stopping_a_sibling()
-> anyhow::Result<()> {
    let engine = engine()?;
    let guest = wasmtime::Module::new(
        &engine,
        r#"(module
        (func (export "run") (result i32) i32.const 7)
        (func (export "trap") unreachable)
    )"#,
    )?;
    let sibling = Arc::new(Worker::default());
    let retained = EpochTicker::start_observed(&engine, Duration::from_millis(1), sibling.clone());
    tokio::time::timeout(crate::support::HANG_GUARD, sibling.ready.notified()).await?;
    for cycle in 0..24 {
        let worker = Arc::new(Worker::default());
        let ticker = EpochTicker::start_observed(&engine, Duration::from_millis(1), worker.clone());
        tokio::time::timeout(crate::support::HANG_GUARD, worker.ready.notified()).await?;
        let mut store = store(&engine, HostState::denied());
        let instance = wasmtime::Instance::new_async(&mut store, &guest, &[]).await?;
        let run = instance.get_typed_func::<(), i32>(&mut store, "run")?;
        assert_eq!(run.call_async(&mut store, ()).await?, 7);
        let trap = instance.get_typed_func::<(), ()>(&mut store, "trap")?;
        let error = trap.call_async(&mut store, ()).await.unwrap_err();
        assert_eq!(
            error.downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::UnreachableCodeReached)
        );
        if cycle % 2 == 0 {
            drop(store);
        }
        drop(ticker);
        assert_eq!(worker.started.load(Ordering::SeqCst), 1);
        assert_eq!(
            worker.stopped.load(Ordering::SeqCst),
            1,
            "owned worker did not join in cycle {cycle}"
        );
        assert_eq!(sibling.started.load(Ordering::SeqCst), 1);
        assert_eq!(sibling.stopped.load(Ordering::SeqCst), 0);
    }
    drop(retained);
    assert_eq!(sibling.stopped.load(Ordering::SeqCst), 1);
    Ok(())
}
