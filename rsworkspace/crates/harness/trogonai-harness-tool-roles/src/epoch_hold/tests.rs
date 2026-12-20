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
    let _hold = EpochHold::new(&EPOCH_CLOCK, &engine).expect("hold");
    // Only a failure spins this long; a ticker that load keeps off the CPU
    // still gets there.
    let spun = spin_for(&engine, Duration::from_secs(60)).await;
    assert!(spun.is_err(), "a held engine's epoch must reach the guest");
}

#[tokio::test]
async fn an_engine_without_a_hold_does_not_tick() {
    let engine = engine().expect("engine");
    drop(EpochHold::new(&EPOCH_CLOCK, &engine).expect("hold"));
    let _other = EpochHold::new(&EPOCH_CLOCK, &crate::engine().expect("another engine")).expect("hold");
    spin_for(&engine, EPOCH_TICK * 5)
        .await
        .expect("no tick reaches an engine after its last hold is dropped");
}

#[test]
fn taking_and_dropping_a_hold_does_not_wait_for_a_tick() {
    // The clock ticks so rarely that a hold which waits for a tick, or for the
    // ticker to stop, cannot be mistaken for one that load slowed down.
    const SLOW_TICK: Duration = Duration::from_secs(120);
    static SLOW_CLOCK: EpochClock = EpochClock::new(SLOW_TICK);
    let engine = engine().expect("engine");
    let started = Instant::now();
    drop(EpochHold::new(&SLOW_CLOCK, &engine).expect("hold"));
    let took = started.elapsed();
    assert!(took < SLOW_TICK, "the hold waited for an epoch tick; it took {took:?}");
}

#[test]
fn overlapping_holds_keep_one_entry_until_the_last_is_dropped() {
    let engine = engine().expect("engine");
    let count = || {
        let held = EPOCH_CLOCK.held();
        slot(&held, &engine).map_or(0, |index| held[index].1)
    };
    let first = EpochHold::new(&EPOCH_CLOCK, &engine).expect("hold");
    let second = EpochHold::new(&EPOCH_CLOCK, &engine).expect("hold");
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
