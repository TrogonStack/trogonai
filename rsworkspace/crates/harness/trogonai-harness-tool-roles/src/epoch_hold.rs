//! One process-wide thread that advances the epoch of every engine with a call
//! in flight.
//!
//! Wasmtime's epoch interruption expects one ticker per engine, not one per
//! store: the epoch is engine-wide, so a ticker per call both costs a thread
//! start and join on every call and makes the epoch run faster the more calls
//! overlap. Here a call takes an [`EpochHold`], which only counts the call in
//! a shared table, and a single thread ticks each engine in the table once
//! per [`EPOCH_TICK`].

use std::io;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use wasmtime::Engine;

use crate::EPOCH_TICK;

/// Engines with at least one hold, each with its number of holds.
static HELD: Mutex<Vec<(Engine, usize)>> = Mutex::new(Vec::new());

/// Wakes the ticker when the first hold arrives after an idle spell.
static WAKE: Condvar = Condvar::new();

/// Whether the ticker thread is running; once started it runs for the rest of
/// the process. A failed start leaves it `false` so the next hold tries again.
static TICKER: Mutex<bool> = Mutex::new(false);

/// Keeps an engine's epoch advancing every [`EPOCH_TICK`] while held.
///
/// Taking and dropping a hold only updates a shared table: it never starts or
/// joins a thread, so a short call does not wait on a tick. However many holds
/// an engine has, its epoch advances once per tick. With no holds the ticker
/// thread sleeps until the next one is taken. The ticks are shared, so a
/// call's first tick can come anywhere up to one [`EPOCH_TICK`] after its hold
/// is taken.
#[must_use = "the epoch stops advancing for this call when the hold is dropped"]
pub(crate) struct EpochHold {
    engine: Engine,
}

impl EpochHold {
    /// Counts one call on `engine` until the hold is dropped.
    ///
    /// Fails, without counting the call, when the ticker thread is not
    /// running and cannot be started; a later hold starts it again.
    pub(crate) fn new(engine: &Engine) -> io::Result<Self> {
        start_once(&TICKER, spawn_ticker)?;
        let mut held = held();
        match slot(&held, engine) {
            Some(index) => held[index].1 += 1,
            None => {
                held.push((engine.clone(), 1));
                WAKE.notify_one();
            }
        }
        Ok(Self { engine: engine.clone() })
    }
}

impl Drop for EpochHold {
    fn drop(&mut self) {
        let mut held = held();
        if let Some(index) = slot(&held, &self.engine) {
            held[index].1 -= 1;
            if held[index].1 == 0 {
                held.swap_remove(index);
            }
        }
    }
}

fn held() -> MutexGuard<'static, Vec<(Engine, usize)>> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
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

fn spawn_ticker() -> io::Result<()> {
    std::thread::Builder::new()
        .name("trogonai-wasm-epoch".to_owned())
        .spawn(|| {
            loop {
                drop(
                    WAKE.wait_while(held(), |held| held.is_empty())
                        .unwrap_or_else(PoisonError::into_inner),
                );
                std::thread::sleep(EPOCH_TICK);
                for (engine, _) in held().iter() {
                    engine.increment_epoch();
                }
            }
        })
        .map(drop)
}

#[cfg(test)]
mod tests;
