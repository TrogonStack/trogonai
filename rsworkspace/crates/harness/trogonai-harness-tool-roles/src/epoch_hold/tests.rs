use std::time::{Duration, Instant};

use wasmtime::{Instance, Module, Store};

use super::*;
use crate::engine;

/// A store on `engine` that traps at the first epoch tick it sees.
fn trapping_store(engine: &Engine) -> Store<()> {
    let mut store = Store::new(engine, ());
    store.set_epoch_deadline(1);
    store.epoch_deadline_trap();
    store
}

/// Runs a guest loop for about `spin` of host time; `Err` when an epoch tick
/// interrupted it.
async fn spin_for(engine: &Engine, spin: Duration) -> Result<(), wasmtime::Error> {
    let module = Module::new(
        engine,
        r#"(module
                (import "host" "elapsed" (func $elapsed (result i32)))
                (func (export "spin") (param $until i32)
                    (loop $again
                        (br_if $again (i32.lt_u (call $elapsed) (local.get $until))))))"#,
    )?;
    let mut store = trapping_store(engine);
    let started = Instant::now();
    let elapsed = wasmtime::Func::wrap(&mut store, move || {
        u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX)
    });
    let instance = Instance::new_async(&mut store, &module, &[elapsed.into()]).await?;
    let spin_guest = instance.get_typed_func::<u32, ()>(&mut store, "spin")?;
    let until = u32::try_from(spin.as_millis()).expect("a short spin");
    spin_guest.call_async(&mut store, until).await
}

#[tokio::test]
async fn a_held_engine_ticks_and_interrupts_a_spinning_guest() {
    let engine = engine().expect("engine");
    let _hold = EpochHold::new(&engine).expect("hold");
    let spun = spin_for(&engine, EPOCH_TICK * 50).await;
    assert!(spun.is_err(), "a held engine's epoch must reach the guest");
}

#[tokio::test]
async fn an_engine_without_a_hold_does_not_tick() {
    let engine = engine().expect("engine");
    drop(EpochHold::new(&engine).expect("hold"));
    let _other = EpochHold::new(&crate::engine().expect("another engine")).expect("hold");
    spin_for(&engine, EPOCH_TICK * 5)
        .await
        .expect("no tick reaches an engine after its last hold is dropped");
}

#[test]
fn taking_and_dropping_a_hold_does_not_wait_for_a_tick() {
    let engine = engine().expect("engine");
    // A hold that joins its ticker takes at least one whole tick, because the
    // ticker sleeps a tick before it can be joined. So a single take and drop
    // that finishes inside a tick shows that holds do not wait. Load stalls
    // some holds, which a bound on the total time counts against the test,
    // but it rarely stalls all of them.
    let mut fastest = Duration::MAX;
    for _ in 0..100 {
        let started = Instant::now();
        drop(EpochHold::new(&engine).expect("hold"));
        fastest = fastest.min(started.elapsed());
        if fastest < EPOCH_TICK {
            break;
        }
    }
    assert!(
        fastest < EPOCH_TICK,
        "every hold took a whole epoch tick or longer; the fastest took {fastest:?}"
    );
}

#[test]
fn overlapping_holds_keep_one_entry_until_the_last_is_dropped() {
    let engine = engine().expect("engine");
    let count = || {
        let held = held();
        slot(&held, &engine).map_or(0, |index| held[index].1)
    };
    let first = EpochHold::new(&engine).expect("hold");
    let second = EpochHold::new(&engine).expect("hold");
    assert_eq!(count(), 2);
    drop(first);
    assert_eq!(count(), 1);
    drop(second);
    assert_eq!(count(), 0);
}

#[test]
fn a_failed_ticker_start_is_an_error_and_the_next_hold_tries_again() {
    let started = Mutex::new(false);
    let failed = start_once(&started, || Err(io::Error::other("no threads left")));
    assert!(failed.is_err(), "a failed start reaches the caller");
    let mut spawns = 0;
    start_once(&started, || {
        spawns += 1;
        Ok(())
    })
    .expect("the retry starts the ticker");
    start_once(&started, || {
        spawns += 1;
        Ok(())
    })
    .expect("a running ticker is not started again");
    assert_eq!(spawns, 1);
}
