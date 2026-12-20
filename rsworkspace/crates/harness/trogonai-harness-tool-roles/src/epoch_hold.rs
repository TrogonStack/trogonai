//! One thread per [`EpochClock`] that advances the epoch of every engine with a
//! call in flight.
//!
//! Wasmtime's epoch interruption expects one ticker per engine, not one per
//! store: the epoch is engine-wide, so a ticker per call both costs a thread
//! start and join on every call and makes the epoch run faster the more calls
//! overlap. Here a call takes an [`EpochHold`], which only counts the call in
//! its clock's table, and a single thread ticks each engine in the table once
//! per tick. Every call of the process shares [`EPOCH_CLOCK`].

use std::io;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use wasmtime::Engine;

use crate::EPOCH_TICK;

/// The clock every component call runs under.
pub(crate) static EPOCH_CLOCK: EpochClock = EpochClock::new(EPOCH_TICK);

/// The engines whose epoch advances, and the thread that advances them.
pub(crate) struct EpochClock {
    /// How long the ticker sleeps between ticks.
    tick: Duration,
    /// Engines with at least one hold, each with its number of holds.
    held: Mutex<Vec<(Engine, usize)>>,
    /// Wakes the ticker when the first hold arrives after an idle spell.
    wake: Condvar,
    /// Whether the ticker thread is running; once started it runs for the rest
    /// of the process. A failed start leaves it `false` so the next hold tries
    /// again.
    ticking: Mutex<bool>,
}

impl EpochClock {
    /// A clock that advances held engines once per `tick`. Its thread starts
    /// with its first hold.
    pub(crate) const fn new(tick: Duration) -> Self {
        Self {
            tick,
            held: Mutex::new(Vec::new()),
            wake: Condvar::new(),
            ticking: Mutex::new(false),
        }
    }

    /// Whether a hold was ever taken on this clock.
    #[cfg(test)]
    pub(crate) fn was_held(&self) -> bool {
        *self.ticking.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn held(&self) -> MutexGuard<'_, Vec<(Engine, usize)>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn spawn_ticker(&'static self) -> io::Result<()> {
        std::thread::Builder::new()
            .name("trogonai-wasm-epoch".to_owned())
            .spawn(move || {
                loop {
                    drop(
                        self.wake
                            .wait_while(self.held(), |held| held.is_empty())
                            .unwrap_or_else(PoisonError::into_inner),
                    );
                    std::thread::sleep(self.tick);
                    for (engine, _) in self.held().iter() {
                        engine.increment_epoch();
                    }
                }
            })
            .map(drop)
    }
}

/// Keeps an engine's epoch advancing on every tick of a clock while held.
///
/// Taking and dropping a hold only updates the clock's table: it never joins a
/// thread, so a short call does not wait on a tick. However many holds an
/// engine has, its epoch advances once per tick. With no holds the ticker
/// thread sleeps until the next one is taken. The ticks are shared, so a
/// call's first tick can come anywhere up to one whole tick after its hold is
/// taken.
#[must_use = "the epoch stops advancing for this call when the hold is dropped"]
pub(crate) struct EpochHold {
    clock: &'static EpochClock,
    engine: Engine,
}

impl EpochHold {
    /// Counts one call on `engine` until the hold is dropped.
    ///
    /// Fails, without counting the call, when `clock`'s ticker thread is not
    /// running and cannot be started; a later hold starts it again.
    pub(crate) fn new(clock: &'static EpochClock, engine: &Engine) -> io::Result<Self> {
        start_once(&clock.ticking, || clock.spawn_ticker())?;
        let mut held = clock.held();
        match slot(&held, engine) {
            Some(index) => held[index].1 += 1,
            None => {
                held.push((engine.clone(), 1));
                clock.wake.notify_one();
            }
        }
        Ok(Self {
            clock,
            engine: engine.clone(),
        })
    }
}

impl Drop for EpochHold {
    fn drop(&mut self) {
        let mut held = self.clock.held();
        if let Some(index) = slot(&held, &self.engine) {
            held[index].1 -= 1;
            if held[index].1 == 0 {
                held.swap_remove(index);
            }
        }
    }
}

/// Where `engine` sits in the table, if it has a hold.
fn slot(held: &[(Engine, usize)], engine: &Engine) -> Option<usize> {
    held.iter().position(|(held, _)| Engine::same(held, engine))
}

/// Runs `spawn` unless `started` says an earlier run succeeded, and records
/// success so it never runs twice.
fn start_once(started: &Mutex<bool>, spawn: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let mut started = started.lock().unwrap_or_else(PoisonError::into_inner);
    if !*started {
        spawn()?;
        *started = true;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
