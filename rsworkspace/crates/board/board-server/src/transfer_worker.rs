use std::panic::AssertUnwindSafe;

use board_runtime::Store;
use futures_util::FutureExt;
use tokio::sync::oneshot;
use tokio::time::sleep;

use crate::constants::{TRANSFER_RECOVERY_INTERVAL, TRANSFER_RECOVERY_MAX_BACKOFF};

pub(super) async fn run(local: Store, mut stop: oneshot::Receiver<()>) {
    let mut delay = TRANSFER_RECOVERY_INTERVAL;
    loop {
        let recovered = tokio::select! {
            biased;
            _ = &mut stop => return,
            result = AssertUnwindSafe(local.reconcile_local_transfer_permits()).catch_unwind() => result,
        };
        match recovered {
            Ok(Ok(())) => delay = TRANSFER_RECOVERY_INTERVAL,
            Ok(Err(error)) => {
                tracing::warn!(%error, "local transfer recovery will retry");
                delay = (delay * 2).min(TRANSFER_RECOVERY_MAX_BACKOFF);
            }
            Err(_) => {
                tracing::error!("local transfer recovery panicked and will restart");
                delay = (delay * 2).min(TRANSFER_RECOVERY_MAX_BACKOFF);
            }
        }
        tokio::select! {
            _ = &mut stop => return,
            () = sleep(delay) => {}
        }
    }
}

#[cfg(test)]
mod tests;
