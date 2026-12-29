//! One host-owned budget covers the full guest lifecycle.

use std::num::NonZeroU64;
use std::time::Duration;

use tokio::time::{Instant, sleep_until};
use wasmtime::{Store, Trap};

use super::constants::FUEL_PER_YIELD;

/// Execution limits chosen by the launcher for one hosted ACP connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostedLimits {
    /// Wasmtime instruction fuel shared across instantiation, initialization, run and shutdown.
    pub fuel: NonZeroU64,
    /// Elapsed time from instantiation through shutdown, including input and model waits.
    pub timeout: Duration,
}

impl Default for HostedLimits {
    fn default() -> Self {
        Self {
            fuel: NonZeroU64::new(100_000_000_000).unwrap_or(NonZeroU64::MIN),
            timeout: Duration::from_secs(15 * 60),
        }
    }
}

impl HostedLimits {
    pub(super) fn deadline(self) -> anyhow::Result<Instant> {
        let now = Instant::now();
        now.checked_add(self.timeout)
            .filter(|deadline| *deadline > now)
            .ok_or_else(|| anyhow::anyhow!("invalid hosted guest timeout"))
    }

    pub(super) fn configure<T: 'static>(self, store: &mut Store<T>) -> anyhow::Result<()> {
        store.set_fuel(self.fuel.get())?;
        store.fuel_async_yield_interval(Some(FUEL_PER_YIELD))?;
        Ok(())
    }
}

pub(super) async fn drive(deadline: Instant, guest: impl Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
    let result = tokio::select! {
        biased;
        () = sleep_until(deadline) => anyhow::bail!("hosted guest deadline exceeded"),
        result = guest => result,
    };
    anyhow::ensure!(Instant::now() < deadline, "hosted guest deadline exceeded");
    match result {
        Err(error) if matches!(error.downcast_ref::<Trap>(), Some(Trap::OutOfFuel)) => {
            Err(error.context("hosted guest fuel exhausted"))
        }
        result => result,
    }
}

#[cfg(test)]
mod tests;
